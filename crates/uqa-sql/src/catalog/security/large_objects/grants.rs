//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SELECT and UPDATE share one grantor and retain a separate grant-option path for each right.

use super::{LargeObjectMetadata, LargeObjectPrivileges};
use crate::{
    ast::{DefaultAclObject, GrantTableStmt},
    catalog::security::{
        object_acl::UsageGrantRoles,
        object_grants,
        rights::{ObjectRights, Privilege},
    },
    SQLError, SQLNotice,
};
use std::collections::BTreeSet;
use uqa_core::catalog_role::RoleIdentity;

impl From<ObjectRights> for LargeObjectPrivileges {
    fn from(rights: ObjectRights) -> Self {
        Self {
            select: rights.contains(Privilege::Select),
            update: rights.contains(Privilege::Update),
        }
    }
}

impl LargeObjectPrivileges {
    pub fn requested(statement: &GrantTableStmt) -> Result<Self, SQLError> {
        if statement
            .privileges
            .iter()
            .any(|spec| !spec.columns.is_empty())
        {
            return Err(SQLError::Routine {
                sqlstate: "0LP01".into(),
                message: "column privileges are only valid for relations".into(),
            });
        }
        Ok(DefaultAclObject::LargeObject
            .requested(&statement.privileges)?
            .into())
    }
}

impl LargeObjectMetadata {
    pub fn remove_role_grants(&mut self, roles: &BTreeSet<RoleIdentity>) -> Result<(), SQLError> {
        if let Some(entries) = &mut self.acl {
            object_grants::remove_role_grants(
                self.owner,
                entries,
                DefaultAclObject::LargeObject.rights(),
                roles,
            )?;
        }
        Ok(())
    }

    pub fn change_acl(
        &mut self,
        oid: u32,
        statement: &GrantTableStmt,
        requested: LargeObjectPrivileges,
        subjects: &UsageGrantRoles<'_>,
    ) -> Result<Option<SQLNotice>, SQLError> {
        let (next, warning) = self.grants().change(
            statement,
            requested.into(),
            subjects,
            DefaultAclObject::LargeObject.rights(),
            "large object",
            &format!("large object {oid}"),
        )?;
        self.acl = Some(next);
        Ok(warning)
    }
}
