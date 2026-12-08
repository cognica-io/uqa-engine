//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Foreign-wrapper catalog identity, separate from server names and source adapters.

use super::roles::{identity::RoleSubject, RoleIdentity};
use crate::catalog::roles::RoleDefinitions;
use crate::{ast::FunctionBinding, SQLError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod registry;
pub use registry::{CapturedForeignWrappers, ForeignWrappers};

/// Implementations already provided by the host. A SQL name alone never selects one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NativeForeignWrapper {
    Memory,
    DuckDB,
    Arrow,
}

impl NativeForeignWrapper {
    pub const ALL: [Self; 3] = [Self::Memory, Self::DuckDB, Self::Arrow];

    pub const fn handler_name(self) -> &'static str {
        match self {
            Self::Memory => "memory_fdw_handler",
            Self::DuckDB => "duckdb_fdw_handler",
            Self::Arrow => "arrow_fdw_handler",
        }
    }

    pub fn handler_oid(self) -> i64 {
        super::oids::stable_oid("native-fdw-handler", self.handler_name())
    }

    pub fn for_handler(oid: u32) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|native| native.handler_oid() == i64::from(oid))
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Memory => "memory_fdw",
            Self::DuckDB => "duckdb_fdw",
            Self::Arrow => "arrow_fdw",
        }
    }

    /// Native wrappers occupy reserved addresses in their own catalog class, below user OIDs.
    pub const fn reference(self) -> ForeignWrapperReference {
        let (oid, tag) = match self {
            Self::Memory => (1, 1),
            Self::DuckDB => (2, 2),
            Self::Arrow => (3, 3),
        };
        let mut object_id = *b"UQA native FDW\0\0";
        object_id[15] = tag;
        ForeignWrapperReference { oid, object_id }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForeignWrapperHandler {
    None,
    Native(NativeForeignWrapper),
    Function(ForeignWrapperFunction),
}

/// Keep `PostgreSQL`'s routine OID even when a validator removes itself during creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForeignWrapperFunction {
    pub oid: u32,
    pub binding: FunctionBinding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForeignWrapperReference {
    pub oid: u32,
    pub object_id: [u8; 16],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForeignWrapperDefinition {
    pub name: String,
    pub identity: ForeignWrapperReference,
    pub owner: RoleIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_acl: Option<Vec<crate::ast::ObjectACLEntry>>,
    pub handler: ForeignWrapperHandler,
    pub validator: Option<ForeignWrapperFunction>,
    /// Catalog option arrays retain declaration order, even when execution later needs a map.
    pub options: Vec<(String, String)>,
}

impl ForeignWrapperDefinition {
    /// The installation grants USAGE on the original native wrappers to PUBLIC. Replacements have the ordinary owner-only FDW default.
    pub fn catalog_usage_acl(&self) -> Option<std::borrow::Cow<'_, [crate::ast::ObjectACLEntry]>> {
        if let Some(acl) = &self.usage_acl {
            return Some(std::borrow::Cow::Borrowed(acl));
        }
        if matches!(self.handler, ForeignWrapperHandler::Native(native) if self.identity == native.reference())
        {
            let entry = |role| crate::ast::ObjectACLEntry {
                role,
                grantor: self.owner,
                grant_option: false,
            };
            return Some(std::borrow::Cow::Owned(vec![
                entry(Some(self.owner)),
                entry(None),
            ]));
        }
        None
    }

    pub fn require_handler(&self) -> Result<(), SQLError> {
        if matches!(self.handler, ForeignWrapperHandler::None) {
            return Err(SQLError::Routine {
                sqlstate: "55000".into(),
                message: format!("foreign-data wrapper \"{}\" has no handler", self.name),
            });
        }
        Ok(())
    }
}

pub fn native_wrappers() -> ForeignWrappers {
    ForeignWrappers::try_from_iter(
        [
            NativeForeignWrapper::Memory,
            NativeForeignWrapper::DuckDB,
            NativeForeignWrapper::Arrow,
        ]
        .into_iter()
        .map(|native| {
            let name = native.name().to_owned();
            (
                name.clone(),
                ForeignWrapperDefinition {
                    name,
                    identity: native.reference(),
                    owner: RoleIdentity::BOOTSTRAP,
                    usage_acl: None,
                    handler: ForeignWrapperHandler::Native(native),
                    validator: None,
                    options: Vec::new(),
                },
            )
        }),
    )
    .expect("fixed native foreign-wrapper catalog")
}

impl ForeignWrapperFunction {
    /// Stored catalog callbacks carry a resolved routine identity, independently of whether it still exists.
    pub(super) fn has_valid_identity(&self) -> bool {
        let function = &self.binding;
        self.oid != 0
            && function
                .builtin_oid
                .is_none_or(|oid| function.builtin && oid.get() == self.oid)
            && (function.builtin || self.oid >= super::oids::FIRST_NORMAL_OBJECT_ID)
            && !function.name.is_empty()
            && function.resolution_error.is_none()
            && function.dispatch.is_none()
            && (function.builtin || function.object_id.is_some_and(|id| id != [0; 16]))
    }
}

/// A missing callback is a valid retained reference; a live callback must agree with its saved OID and incarnation.
pub fn validate_functions(
    wrappers: &ForeignWrappers,
    routines: &crate::routines::lifecycle::RoutineRegistry,
) -> Result<(), SQLError> {
    validate_functions_with_control(
        wrappers,
        routines,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

mod callbacks;
pub use callbacks::{validate_functions_from_input, validate_functions_with_control};

/// A stored reference must keep its selected incarnation when a wrapper name is reused.
pub fn bound_wrapper<'a>(
    wrappers: &'a ForeignWrappers,
    name: &str,
    reference: ForeignWrapperReference,
) -> Result<&'a ForeignWrapperDefinition, SQLError> {
    reference.resolve(wrappers.get(name))
}

impl ForeignWrapperReference {
    /// Resolve an already selected catalog row without rebinding a replaced name.
    pub fn resolve(
        self,
        current: Option<&ForeignWrapperDefinition>,
    ) -> Result<&ForeignWrapperDefinition, SQLError> {
        current
            .filter(|wrapper| wrapper.identity == self)
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "XX000".into(),
                message: format!("cache lookup failed for foreign-data wrapper {}", self.oid),
            })
    }
}

/// Validate the complete candidate before publishing any restored wrapper.
pub fn validate_wrappers(
    wrappers: &ForeignWrappers,
    roles: &RoleDefinitions,
) -> Result<(), SQLError> {
    let mut oids = BTreeSet::new();
    let mut identities = BTreeSet::new();
    for (name, wrapper) in wrappers {
        if name.is_empty() || name.contains('\0') || name != &wrapper.name {
            return Err(invalid(name, "invalid catalog name"));
        }
        let identity = wrapper.identity;
        let valid_identity = identity.oid >= super::oids::FIRST_NORMAL_OBJECT_ID
            || matches!(wrapper.handler, ForeignWrapperHandler::Native(native) if identity == native.reference());
        if !valid_identity
            || !oids.insert(identity.oid)
            || identity.object_id == [0; 16]
            || !identities.insert(identity.object_id)
        {
            return Err(invalid(name, "invalid or duplicate catalog identity"));
        }
        if !wrapper.owner.is_valid() || wrapper.owner.role_definition(roles).is_none() {
            return Err(invalid(name, "owner references a missing or replaced role"));
        }
        let mut options = BTreeSet::new();
        for (option, _) in &wrapper.options {
            if option.is_empty() || option.contains(['\0', '=']) || !options.insert(option) {
                return Err(invalid(name, "invalid or duplicate option name"));
            }
        }
        let handler = match &wrapper.handler {
            ForeignWrapperHandler::Function(function) => Some(function),
            _ => None,
        };
        for reference in handler.into_iter().chain(wrapper.validator.as_ref()) {
            if !reference.has_valid_identity() {
                return Err(invalid(name, "invalid bound function identity"));
            }
        }
    }
    Ok(())
}

fn invalid(name: &str, reason: &str) -> SQLError {
    SQLError::Internal(format!("foreign-data wrapper `{name}`: {reason}"))
}

#[cfg(test)]
mod tests;
