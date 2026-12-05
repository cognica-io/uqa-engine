//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

pub mod foreign_tables;

use uqa_core::memory::OwnedMap;
pub mod acl_command;
pub mod acl_warning;
pub mod authority;
pub mod capture;
pub mod columns;
pub mod default_acl;
pub mod dependencies;
pub mod drop_owned;
mod grant_paths;
pub mod projected_input;
pub mod rights;
mod role_bindings;
pub mod schema;
pub mod schema_binding;
pub mod schema_registry;
pub use schema_binding::BoundSchemaSecurity;
pub mod table;
pub mod table_binding;
pub use table_binding::BoundTableSecurity;
pub use uqa_core::catalog_acl::{ACLGrantee, TableACLEntry, TablePrivileges};

/// Complete table-shaped relation security state. Ownership and ACL changes are published through one value so readers cannot observe a torn authorization state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSecurity {
    pub role_owner: String,
    pub acl: Option<Vec<TableACLEntry>>,
    pub column_acls: OwnedMap<String, Vec<TableACLEntry>>,
}

impl TableSecurity {
    pub fn from_legacy(row: uqa_core::catalog_acl::LegacyRelationSecurity) -> Self {
        Self {
            role_owner: row.role_owner,
            acl: row.acl,
            column_acls: row.column_acls,
        }
    }

    pub fn owner(role_owner: impl Into<String>) -> Self {
        Self {
            role_owner: role_owner.into(),
            acl: None,
            column_acls: OwnedMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaSecurity {
    pub role_owner: String,
    pub acl: Option<Vec<uqa_core::catalog_schema::SchemaACLEntry>>,
}

impl SchemaSecurity {
    pub fn from_row(row: uqa_core::catalog_schema::SchemaRow) -> (String, Self) {
        (
            row.name,
            Self {
                role_owner: row.role_owner,
                acl: row.acl,
            },
        )
    }

    pub fn row(&self, name: impl Into<String>) -> uqa_core::catalog_schema::SchemaRow {
        uqa_core::catalog_schema::SchemaRow {
            name: name.into(),
            role_owner: self.role_owner.clone(),
            acl: self.acl.clone(),
        }
    }

    pub fn legacy(name: &str) -> Self {
        let (_, security) = Self::from_row(uqa_core::catalog_schema::SchemaRow::legacy(name));
        security
    }
}

pub mod schema_inquiry;

pub mod database;
pub mod database_inquiry;

pub mod sequence;
pub mod sequence_binding;
pub use sequence_binding::BoundSequenceSecurity;
pub mod sequence_grants;
pub mod sequence_inquiry;
pub mod sequence_registry;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceSecurity {
    pub role_owner: String,
    pub acl: Option<Vec<uqa_core::catalog_sequence::SequenceACLEntry>>,
}

pub mod table_inquiry;

pub mod view_ownership;

pub mod builtin_routines;
pub mod grants;
pub mod large_objects;
#[cfg(test)]
mod native_authority_tests;
pub mod object_acl;
mod object_grants;
pub mod parameters;
pub mod privilege_inquiries;
pub mod system_relations;
pub mod table_grants;
pub mod type_inquiry;
pub mod type_privileges;

pub mod view_authorization;

pub mod ownership;

#[cfg(test)]
mod owner_privileges;
