//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One catalog generation owns both complete operators and forward references.

mod record;
#[cfg(test)]
mod tests;

use super::OperandType;
use crate::{
    catalog::{
        dependencies::{ObjectAddress, PROCEDURE_CLASS, TYPE_CLASS},
        named_definitions::{sealed, CapturedDefinitions, DefinitionRegistry, StoredDefinition},
    },
    SQLError,
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uqa_core::{
    catalog_role::RoleIdentity,
    memory::{Produced, ProductionControl},
};

/// The fixed input contracts of `PostgreSQL` restriction and join estimators.
pub const RESTRICTION_ARGUMENTS: [i64; 4] = [
    crate::catalog::type_metadata::INTERNAL_OID,
    OperandType::Oid as i64,
    crate::catalog::type_metadata::INTERNAL_OID,
    OperandType::Int4 as i64,
];
pub const JOIN_ARGUMENTS: [i64; 5] = [
    crate::catalog::type_metadata::INTERNAL_OID,
    OperandType::Oid as i64,
    crate::catalog::type_metadata::INTERNAL_OID,
    OperandType::Int2 as i64,
    crate::catalog::type_metadata::INTERNAL_OID,
];

#[derive(Clone, Copy, Debug)]
pub struct OperatorSearch<'a> {
    pub name: &'a str,
    pub schema: Option<&'a str>,
    pub arity: usize,
}

impl OperatorSearch<'_> {
    pub fn matches(self, row: &StoredOperator) -> bool {
        row.symbol.as_str() == self.name && row.arguments.inputs().count() == self.arity
    }
}

pub type Operators = DefinitionRegistry<u32, StoredOperator>;
pub type CapturedOperators = CapturedDefinitions<u32, StoredOperator>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorArguments {
    pub left: Option<NonZeroU32>,
    pub right: NonZeroU32,
}

impl OperatorArguments {
    pub fn matches(self, op: &super::BuiltinOperator) -> bool {
        self.left == NonZeroU32::new(op.left as u32) && self.right.get() == op.right as u32
    }

    pub fn reversed(self) -> Option<Self> {
        Some(Self {
            left: Some(self.right),
            right: self.left?,
        })
    }

    #[must_use]
    pub fn procedure_types(self) -> [i64; 2] {
        [
            i64::from(self.left.map_or(0, NonZeroU32::get)),
            i64::from(self.right.get()),
        ]
    }

    pub fn inputs(self) -> impl Iterator<Item = NonZeroU32> {
        self.left.into_iter().chain([self.right])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorImplementation {
    pub function: NonZeroU32,
    pub result: NonZeroU32,
    pub restriction: Option<NonZeroU32>,
    pub join: Option<NonZeroU32>,
    pub hashes: bool,
    pub merges: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorLinks {
    pub commutator: Option<NonZeroU32>,
    pub negator: Option<NonZeroU32>,
}

/// The operator token in the catalog's SQL name representation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct OperatorSymbol([u8; crate::catalog::name::STORAGE_BYTES]);

impl OperatorSymbol {
    pub fn new(name: &str) -> Option<Self> {
        if !crate::catalog::name::valid_stored_identifier(name) {
            return None;
        }
        let mut bytes = [0; crate::catalog::name::STORAGE_BYTES];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        Self::from_bytes(bytes)
    }

    fn from_bytes(bytes: [u8; crate::catalog::name::STORAGE_BYTES]) -> Option<Self> {
        let end = bytes.iter().position(|&byte| byte == 0)?;
        let name = &bytes[..end];
        if name.is_empty() || bytes[end..].iter().any(|&byte| byte != 0) {
            return None;
        }
        // Keep the same token boundaries as a SQL declaration. Persisted names must
        // consume a single operator, including the scanner's rules for trailing signs.
        let name = std::str::from_utf8(name).ok()?;
        let scan = crate::parser::scan(name).ok()?;
        let [token] = scan.tokens.as_slice() else {
            return None;
        };
        if token.start != 0 || usize::try_from(token.end).ok()? != end {
            return None;
        }
        if token.token() != pg_query::protobuf::Token::Op
            && crate::compiler::OperatorLowering::from_syntax(name).is_none()
        {
            return None;
        }
        Some(Self(bytes))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        let end = self
            .0
            .iter()
            .position(|&ch| ch == 0)
            .expect("terminated symbol");
        std::str::from_utf8(&self.0[..end]).expect("operator tokens are ASCII")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredOperator {
    pub oid: NonZeroU32,
    pub namespace: NonZeroU32,
    pub symbol: OperatorSymbol,
    pub owner: RoleIdentity,
    pub arguments: OperatorArguments,
    pub links: OperatorLinks,
    pub implementation: Option<OperatorImplementation>,
    pub temporary: bool,
}

fn invalid(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42P13".into(),
        message: message.into(),
    }
}

impl StoredOperator {
    /// Shells reserve both the identity and the signature. Reciprocal links can be
    /// installed before the referenced procedure is supplied.
    pub fn validate(&self, oid: u32) -> Result<(), SQLError> {
        if oid != self.oid.get() || !self.owner.is_valid() {
            return Err(invalid("invalid operator identity"));
        }
        if self.arguments.left.is_none() && self.links.commutator.is_some() {
            return Err(invalid("only binary operators can have commutators"));
        }
        if let Some(implementation) = self.implementation {
            OperatorProperties::from(implementation).validate(
                self.arguments,
                Some(implementation.result),
                self.links,
            )?;
        }
        if self.links.negator.is_some_and(|link| link.get() == oid) {
            return Err(invalid("operator cannot be its own negator"));
        }
        Ok(())
    }

    /// Links between operators have reciprocal update semantics, independent of
    /// normal dependencies on types and support procedures.
    pub fn dependencies(&self) -> impl Iterator<Item = ObjectAddress> {
        let types = self
            .arguments
            .inputs()
            .chain(self.implementation.map(|entry| entry.result));
        let procedures = self.implementation.into_iter().flat_map(|entry| {
            [Some(entry.function), entry.restriction, entry.join]
                .into_iter()
                .flatten()
        });
        types
            .map(|oid| ObjectAddress::whole(TYPE_CLASS, oid.get()))
            .chain(procedures.map(|oid| ObjectAddress::whole(PROCEDURE_CLASS, oid.get())))
    }
}

/// Planner support attributes remain optional until the implementation is bound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OperatorProperties {
    pub restriction: Option<NonZeroU32>,
    pub join: Option<NonZeroU32>,
    pub hashes: bool,
    pub merges: bool,
}

impl From<OperatorImplementation> for OperatorProperties {
    fn from(value: OperatorImplementation) -> Self {
        Self {
            restriction: value.restriction,
            join: value.join,
            hashes: value.hashes,
            merges: value.merges,
        }
    }
}

impl OperatorProperties {
    pub fn validate(
        self,
        arguments: OperatorArguments,
        result: Option<NonZeroU32>,
        links: OperatorLinks,
    ) -> Result<(), SQLError> {
        if arguments.left.is_none() {
            if self.join.is_some() {
                return Err(invalid("only binary operators can have join selectivity"));
            }
            if self.merges {
                return Err(invalid("only binary operators can merge join"));
            }
            if self.hashes {
                return Err(invalid("only binary operators can hash"));
            }
        }
        if result.is_none_or(|ty| ty.get() != OperandType::Bool as u32) {
            if links.negator.is_some() {
                return Err(invalid("only boolean operators can have negators"));
            }
            if self.restriction.is_some() {
                return Err(invalid(
                    "only boolean operators can have restriction selectivity",
                ));
            }
            if self.join.is_some() {
                return Err(invalid("only boolean operators can have join selectivity"));
            }
            if self.merges {
                return Err(invalid("only boolean operators can merge join"));
            }
            if self.hashes {
                return Err(invalid("only boolean operators can hash"));
            }
        }
        Ok(())
    }
}

impl sealed::Definition for StoredOperator {}
impl StoredDefinition<u32> for StoredOperator {
    fn is_temporary(&self, _: &u32) -> bool {
        self.temporary
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        control.check()?;
        Ok(control.finish(*self, control.empty_reservation())?)
    }
}
