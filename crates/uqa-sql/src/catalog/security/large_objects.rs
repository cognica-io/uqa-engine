//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Large object catalog tuples retain their owner's and grantees' role incarnations.

use super::default_acl::DefaultACLs;
use crate::{
    ast::DefaultACLObject,
    catalog::named_definitions::{
        sealed, CapturedDefinitions, DefinitionRegistry, StoredDefinition,
    },
    plan::copy::SyntaxProduction,
    SQLError,
};
use uqa_core::{
    catalog_role::{BoundACLEntry, RoleIdentity},
    memory::{Produced, ProductionControl},
};

pub type LargeObjects = DefinitionRegistry<u32, LargeObjectMetadata>;
pub type CapturedLargeObjects = CapturedDefinitions<u32, LargeObjectMetadata>;

mod access;
mod grants;
mod inquiry;
mod stored;
pub use access::LargeObjectPrivilege;
pub use inquiry::LargeObjectPrivilegeInquiry;

pub fn object_oid(input: &str) -> Result<u32, SQLError> {
    let value = crate::expr::cast_value(&uqa_core::Value::Str(input.to_owned()), "oid")?;
    let uqa_core::Value::Int(oid) = value else {
        return Err(SQLError::Internal(
            "oid input produced a non-integer".into(),
        ));
    };
    u32::try_from(oid).map_err(|_| SQLError::Internal("oid input exceeded its width".into()))
}
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct LargeObjectPrivileges {
    pub select: bool,
    pub update: bool,
}

impl LargeObjectPrivileges {
    pub(crate) fn mask(self) -> u8 {
        u8::from(self.select) | (u8::from(self.update) << 1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct LargeObjectMetadata {
    pub owner: RoleIdentity,
    pub acl: Option<Vec<BoundACLEntry<LargeObjectPrivileges>>>,
}

impl sealed::Definition for LargeObjectMetadata {}

impl StoredDefinition<u32> for LargeObjectMetadata {
    fn is_temporary(&self, _: &u32) -> bool {
        false
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        let output = SyntaxProduction::new(*control);
        let acl = super::capture::acl(self.acl.as_deref(), &output)?;
        output.finish(Self {
            owner: self.owner,
            acl,
        })
    }
}

impl LargeObjects {
    /// The allocator resolves OID zero before creating a catalog tuple. An explicitly supplied nonzero OID can be below the normal allocation range.
    pub fn create_at(
        &mut self,
        oid: u32,
        owner: RoleIdentity,
        defaults: &DefaultACLs,
    ) -> Result<(), SQLError> {
        if oid == 0 || !owner.is_valid() {
            return Err(SQLError::Internal("invalid large object identity".into()));
        }
        if self.contains_key(&oid) {
            return Err(SQLError::Diagnostic {
                sqlstate: "23505".into(),
                message: "duplicate key value violates unique constraint \"pg_largeobject_metadata_oid_index\"".into(),
                detail: Some(format!("Key (oid)=({oid}) already exists.")),
                hint: None,
            });
        }
        let acl = defaults
            .initial(owner, 0, DefaultACLObject::LargeObject)
            .map(super::default_acl::large_object);
        self.insert(oid, LargeObjectMetadata { owner, acl })
    }

    pub fn require_object(&self, oid: u32) -> Result<&LargeObjectMetadata, SQLError> {
        self.get(&oid).ok_or_else(|| SQLError::Routine {
            sqlstate: "42704".into(),
            message: format!("large object {oid} does not exist"),
        })
    }
}
