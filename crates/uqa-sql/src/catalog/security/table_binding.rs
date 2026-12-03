//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Table and column ACLs retain role incarnations independently of display names.

use super::{role_bindings, TableAclEntry, TablePrivileges, TableSecurity};
use crate::catalog::roles::RoleDefinitions;
use crate::catalog::roles::{RoleIdentity, RoleReference};
use uqa_core::catalog_role::BoundAclEntry;
use uqa_core::memory::OwnedMap;

mod production;
pub(super) mod resolution;
mod validation;
pub use production::{CapturedTablePrivileges, CapturedTableSecurity};

pub type BoundTableAclEntry = BoundAclEntry<TablePrivileges>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundTableSecurity {
    pub role_owner: RoleIdentity,
    pub acl: Option<Vec<BoundTableAclEntry>>,
    pub column_acls: OwnedMap<String, Vec<BoundTableAclEntry>>,
    pub acl_revisions: uqa_core::catalog_acl::RelationAclRevisions,
    pub tuple_locations: uqa_core::catalog_acl::RelationTupleLocations,
}

impl BoundTableSecurity {
    pub fn drop_attribute(
        &mut self,
        column: &str,
        dropped: &crate::catalog::relation_attributes::DroppedAttribute,
        location: uqa_core::TupleLocation,
    ) {
        self.remove_column_acl(column);
        self.tuple_locations.columns.remove(column);
        self.tuple_locations
            .columns
            .insert(dropped.name(), location);
    }

    pub fn rename_attribute(&mut self, from: &str, to: &str, location: uqa_core::TupleLocation) {
        self.rename_column_acl(from, to);
        self.tuple_locations.columns.remove(from);
        self.tuple_locations.columns.insert(to.to_owned(), location);
    }

    pub fn remove_column_acl(&mut self, column: &str) {
        self.column_acls.remove(column);
        self.acl_revisions.columns.remove(column);
    }

    pub fn rename_column_acl(&mut self, from: &str, to: &str) {
        if let Some(acl) = self.column_acls.remove(from) {
            self.column_acls.insert(to.to_owned(), acl);
        }
        if let Some(revision) = self.acl_revisions.columns.remove(from) {
            self.acl_revisions.columns.insert(to.to_owned(), revision);
        }
    }

    /// Adopt the stored authority's original nodes, payloads and node admission without rebuilding the column map.
    pub fn from_row(row: uqa_core::catalog_acl::BoundRelationSecurity) -> Self {
        Self {
            role_owner: row.role_owner,
            acl: row.acl,
            column_acls: row.column_acls,
            acl_revisions: row.acl_revisions,
            tuple_locations: row.tuple_locations,
        }
    }

    pub fn row(&self) -> uqa_core::catalog_acl::BoundRelationSecurity {
        uqa_core::catalog_acl::BoundRelationSecurity {
            role_owner: self.role_owner,
            acl: self.acl.clone(),
            column_acls: self.column_acls.clone(),
            acl_revisions: self.acl_revisions.clone(),
            tuple_locations: self.tuple_locations.clone(),
        }
    }

    pub fn owner(role_owner: RoleIdentity) -> Self {
        Self {
            role_owner,
            acl: None,
            column_acls: OwnedMap::new(),
            acl_revisions: uqa_core::catalog_acl::RelationAclRevisions::default(),
            tuple_locations: uqa_core::catalog_acl::RelationTupleLocations::default(),
        }
    }

    pub fn owner_reference(
        &self,
        roles: &RoleDefinitions,
    ) -> Result<RoleReference, crate::SQLError> {
        owner_reference_with_control(
            self.role_owner,
            roles,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
    }

    pub fn bind(security: &TableSecurity, roles: &RoleDefinitions) -> Result<Self, String> {
        let bind = |name: &str| role_bindings::bind_role(roles, name, "table");
        let entries = |entries: &[TableAclEntry]| {
            entries
                .iter()
                .map(|entry| {
                    Ok(BoundTableAclEntry {
                        role: entry.role.role_name().map(bind).transpose()?,
                        grantor: bind(entry.grantor.as_deref().unwrap_or(&security.role_owner))?,
                        privileges: entry.privileges,
                        grant_options: entry.grant_options,
                    })
                })
                .collect::<Result<Vec<_>, String>>()
        };
        Ok(Self {
            role_owner: bind(&security.role_owner)?,
            acl_revisions: uqa_core::catalog_acl::RelationAclRevisions::default(),
            tuple_locations: uqa_core::catalog_acl::RelationTupleLocations::default(),
            acl: security.acl.as_deref().map(entries).transpose()?,
            column_acls: security
                .column_acls
                .iter()
                .map(|(column, acl)| Ok((column.clone(), entries(acl)?)))
                .collect::<Result<_, String>>()?,
        })
    }

    /// Resolve names only from the role view accompanying this security snapshot.
    pub fn resolve(&self, roles: &RoleDefinitions) -> Result<TableSecurity, String> {
        resolve_privileges(
            self.role_owner,
            self.acl.as_deref(),
            self.column_acls.iter(),
            roles,
        )
    }

    pub fn validate(
        &self,
        columns: Option<&[String]>,
        roles: &RoleDefinitions,
    ) -> Result<(), String> {
        self.validate_with_control(
            columns.map(|columns| columns.iter().map(String::as_str)),
            roles,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
        .map_err(resolution::diagnostic)
    }

    pub fn depends_on(&self, role: RoleIdentity) -> bool {
        self.role_owner == role
            || self
                .acl
                .iter()
                .flatten()
                .chain(self.column_acls.values().flatten())
                .any(|entry| entry.role == Some(role) || entry.grantor == role)
    }
}

#[cfg(test)]
mod tests;

/// Resolve a captured owner incarnation against the selected catalog, retaining its admitted name.
pub fn owner_reference_with_control(
    owner: RoleIdentity,
    roles: &RoleDefinitions,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<RoleReference, crate::SQLError> {
    let role = role_bindings::role_definition_with_control(roles, owner, "table", control)?;
    RoleReference::from_definition_with_control(role, control)
}

fn resolve_privileges<'a>(
    owner: RoleIdentity,
    acl: Option<&[BoundTableAclEntry]>,
    columns: impl Iterator<Item = (&'a String, &'a Vec<BoundTableAclEntry>)>,
    roles: &RoleDefinitions,
) -> Result<TableSecurity, String> {
    resolution::resolve(
        owner,
        acl,
        columns,
        roles,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .map(|value| {
        value
            .into_uncontrolled()
            .expect("ordinary privilege projection")
    })
    .map_err(resolution::diagnostic)
}
