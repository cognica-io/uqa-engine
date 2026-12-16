//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! User-defined casts are keyed by the two type identities in `pg_cast`.

use super::{
    dependencies::{ObjectAddress, PROCEDURE_CLASS, TYPE_CLASS},
    named_definitions::{
        sealed, CapturedDefinitions, DefinitionKey, DefinitionRegistry, StoredDefinition,
    },
    operators::OperandType,
};
use crate::{ast::CastContext, type_resolution::CastCatalogRow, SQLError};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uqa_core::memory::{Produced, ProductionControl};

pub type Casts = DefinitionRegistry<CastKey, StoredCast>;
pub type CapturedCasts = CapturedDefinitions<CastKey, StoredCast>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CastKey {
    pub source: NonZeroU32,
    pub target: NonZeroU32,
}

impl CastKey {
    pub(crate) fn for_types(
        source: &crate::ColumnType,
        target: &crate::ColumnType,
    ) -> Option<Self> {
        use crate::catalog::type_metadata::pg_type_oid;
        let oid = |ty: &crate::ColumnType| {
            u32::try_from(pg_type_oid(crate::type_resolution::base_type(ty))).ok()
        };
        Self::new(oid(source)?, oid(target)?)
    }

    pub fn new(source: u32, target: u32) -> Option<Self> {
        Some(Self {
            source: NonZeroU32::new(source)?,
            target: NonZeroU32::new(target)?,
        })
    }
}

/// The selected procedure OID and arity determine the arguments passed at invocation.
/// With the I/O method the type descriptors themselves own the selected procedures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CastConversion {
    Binary,
    InputOutput,
    Function { oid: NonZeroU32, arguments: u8 },
}

/// Nonprocedural casts retain the operation selected in this statement generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CastOperation {
    Binary(CastKey),
    InputOutput(CastKey),
}

impl CastOperation {
    pub(crate) const fn conversion(self) -> CastConversion {
        match self {
            Self::Binary(_) => CastConversion::Binary,
            Self::InputOutput(_) => CastConversion::InputOutput,
        }
    }

    pub(crate) fn from_code(key: CastKey, code: u8) -> Option<Self> {
        [Self::Binary(key), Self::InputOutput(key)]
            .into_iter()
            .find(|operation| operation.conversion().code() == code)
    }

    pub const fn key(self) -> CastKey {
        match self {
            Self::Binary(key) | Self::InputOutput(key) => key,
        }
    }
}

impl CastConversion {
    pub(crate) const fn operation(self, key: CastKey) -> Option<CastOperation> {
        match self {
            Self::Binary => Some(CastOperation::Binary(key)),
            Self::InputOutput => Some(CastOperation::InputOutput(key)),
            Self::Function { .. } => None,
        }
    }

    pub const fn code(self) -> u8 {
        match self {
            Self::Binary => b'b',
            Self::InputOutput => b'i',
            Self::Function { .. } => StoredCast::FUNCTION_METHOD,
        }
    }

    pub const fn function_oid(self) -> Option<NonZeroU32> {
        match self {
            Self::Function { oid, .. } => Some(oid),
            _ => None,
        }
    }

    pub fn check_distinct_types(self, key: CastKey) -> Result<(), SQLError> {
        if key.source == key.target
            && !matches!(
                self,
                Self::Function {
                    arguments: 2 | 3,
                    ..
                }
            )
        {
            return Err(invalid(
                "source data type and target data type are the same",
            ));
        }
        Ok(())
    }
}

fn invalid(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42P17".into(),
        message: message.into(),
    }
}

pub struct CastFunction<'a> {
    pub oid: NonZeroU32,
    pub arguments: &'a [u32],
    pub result: u32,
    pub normal: bool,
    pub returns_set: bool,
}

impl CastFunction<'_> {
    pub const MAX_ARGUMENTS: usize = 3;
    /// Validate the procedure before admitting a new edge to the conversion graph.
    pub fn conversion(
        &self,
        key: CastKey,
        binary: impl Fn(u32, u32) -> bool,
    ) -> Result<CastConversion, SQLError> {
        let arity = self.arguments.len();
        if !(1..=Self::MAX_ARGUMENTS).contains(&arity) {
            return Err(invalid("cast function must take one to three arguments"));
        }
        if !binary(key.source.get(), self.arguments[0]) {
            return Err(invalid(
                "argument of cast function must match or be binary-coercible from source data type",
            ));
        }
        if self
            .arguments
            .get(1)
            .is_some_and(|oid| *oid != OperandType::Int4 as u32)
        {
            return Err(invalid(
                "second argument of cast function must be type integer",
            ));
        }
        if self
            .arguments
            .get(2)
            .is_some_and(|oid| *oid != OperandType::Bool as u32)
        {
            return Err(invalid(
                "third argument of cast function must be type boolean",
            ));
        }
        if !binary(self.result, key.target.get()) {
            return Err(invalid("return data type of cast function must match or be binary-coercible to target data type"));
        }
        if !self.normal {
            return Err(invalid("cast function must be a normal function"));
        }
        if self.returns_set {
            return Err(invalid("cast function must not return a set"));
        }
        let conversion = CastConversion::Function {
            oid: self.oid,
            arguments: u8::try_from(arity).expect("checked procedure arity"),
        };
        conversion.check_distinct_types(key)?;
        Ok(conversion)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredCast {
    pub oid: NonZeroU32,
    pub conversion: CastConversion,
    pub context: CastContext,
    pub temporary: bool,
}

impl StoredCast {
    pub const WIDTH: usize = 7;
    const FUNCTION_METHOD: u8 = b'f';
    pub fn catalog_row(self, key: CastKey) -> CastCatalogRow {
        CastCatalogRow {
            oid: self.oid.get(),
            source: key.source.get(),
            target: key.target.get(),
            function: self.conversion.function_oid().map_or(0, NonZeroU32::get),
            context: self.context.code(),
            method: self.conversion.code(),
        }
    }

    pub fn references(self, key: CastKey) -> impl Iterator<Item = ObjectAddress> {
        [key.source, key.target]
            .into_iter()
            .map(|ty| ObjectAddress::whole(TYPE_CLASS, ty.get()))
            .chain(
                self.conversion
                    .function_oid()
                    .map(|oid| ObjectAddress::whole(PROCEDURE_CLASS, oid.get())),
            )
    }

    pub fn fields(self, key: CastKey) -> [u32; Self::WIDTH] {
        let row = self.catalog_row(key);
        let arity = match self.conversion {
            CastConversion::Function { arguments, .. } => u32::from(arguments),
            _ => 0,
        };
        [
            row.oid,
            row.source,
            row.target,
            row.function,
            u32::from(row.context),
            u32::from(row.method),
            arity,
        ]
    }

    pub fn from_fields(
        [oid, source, target, function, context, method, arguments]: [u32; Self::WIDTH],
    ) -> Option<(CastKey, Self)> {
        let key = CastKey::new(source, target)?;
        let conversion = match (
            u8::try_from(method).ok()?,
            NonZeroU32::new(function),
            arguments,
        ) {
            (method, None, 0) => CastOperation::from_code(key, method)?.conversion(),
            (method, Some(oid), 1..=3) if method == Self::FUNCTION_METHOD => {
                CastConversion::Function {
                    oid,
                    arguments: u8::try_from(arguments).ok()?,
                }
            }
            _ => return None,
        };
        conversion.check_distinct_types(key).ok()?;
        let context = CastContext::from_code(u8::try_from(context).ok()?)?;
        Some((
            key,
            Self {
                oid: NonZeroU32::new(oid)?,
                context,
                conversion,
                temporary: false,
            },
        ))
    }
}

impl sealed::Key for CastKey {}
impl DefinitionKey for CastKey {
    type View = Self;
    fn payload_bytes(&self) -> usize {
        0
    }
}

impl sealed::Definition for StoredCast {}
impl StoredDefinition<CastKey> for StoredCast {
    fn is_temporary(&self, _: &CastKey) -> bool {
        self.temporary
    }
    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        Ok(control.finish(*self, control.empty_reservation())?)
    }
}

/// Resolve a type descriptor from the declared type OID before testing its physical compatibility.
/// A domain or array keeps its own identity even if the base representation is shared.
pub fn binary_compatible(
    source: &crate::ColumnType,
    target: &crate::ColumnType,
) -> Result<(), SQLError> {
    use super::type_metadata::{pg_type_align, pg_type_by_value, pg_type_len};
    use crate::ColumnType;
    let layout = |ty| (pg_type_len(ty), pg_type_by_value(ty), pg_type_align(ty));
    if layout(source) != layout(target) {
        return Err(invalid(
            "source and target data types are not physically compatible",
        ));
    }
    let types = [source, target];
    for (kind, is_type) in [
        (
            "composite",
            (|ty: &ColumnType| matches!(ty, ColumnType::Composite(_))) as fn(&ColumnType) -> bool,
        ),
        ("array", |ty| matches!(ty, ColumnType::Array(_))),
        ("range", |ty| {
            matches!(
                ty,
                ColumnType::Range(_)
                    | ColumnType::DeclaredRange(_)
                    | ColumnType::Multirange(_)
                    | ColumnType::DeclaredMultirange(_)
            )
        }),
        ("enum", |ty| matches!(ty, ColumnType::Enum(_))),
    ] {
        if types.into_iter().any(is_type) {
            return Err(invalid(&format!(
                "{kind} data types are not binary-compatible"
            )));
        }
    }
    if types
        .into_iter()
        .any(|ty| matches!(ty, ColumnType::Domain { .. }))
    {
        return Err(invalid(
            "domain data types must not be marked binary-compatible",
        ));
    }
    Ok(())
}

/// Preserve the selected built-in identity while the resolver decorates its invocation.
pub fn builtin_procedure(
    builtin: super::builtin_routines::BuiltinRoutineIdentity,
    control: &ProductionControl<'_>,
) -> Result<Produced<crate::ast::FunctionBinding>, SQLError> {
    let binding = crate::ast::FunctionBinding::builtin_with_oid(
        builtin.name,
        Some(builtin.nonzero_oid()),
        None,
    );
    Ok(binding.clone_with_control(control)?)
}
#[cfg(test)]
mod tests;
