//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Durable table-shaped ownership and ACL data, independent of SQL binding.

use super::{TableAclEntry, TablePrivileges};
use crate::catalog_role::{BoundAclEntry, RoleIdentity};
use crate::memory::OwnedMap;
use crate::TupleLocation;
use serde::{Deserialize, Serialize};

/// One relation row and its independently writable attribute rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationTupleValues<T> {
    pub relation: Option<T>,
    pub columns: OwnedMap<String, T>,
}

impl<T> Default for RelationTupleValues<T> {
    fn default() -> Self {
        Self {
            relation: None,
            columns: OwnedMap::new(),
        }
    }
}

impl<T: Copy> RelationTupleValues<T> {
    pub fn is_empty(&self) -> bool {
        self.relation.is_none() && self.columns.is_empty()
    }

    pub fn get(&self, column: Option<&str>) -> Option<T> {
        column.map_or(self.relation, |column| self.columns.get(column).copied())
    }
}

/// The heap containing a relation declaration or one of its attribute rows.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RelationTupleKind {
    Relation,
    Attribute,
}

/// Replacement identities used to detect a concurrent ACL change.
pub type RelationAclRevisions = RelationTupleValues<[u8; 16]>;

/// Addresses of the visible row versions in the relation and attribute catalogs.
pub type RelationTupleLocations = RelationTupleValues<TupleLocation>;

impl RelationTupleLocations {
    /// Populate a decoded authority before publication. Existing addresses and predecessor placements pass through the same heap-specific validation.
    pub async fn restore_from<'a, E>(
        &mut self,
        attributes: impl Iterator<Item = std::borrow::Cow<'a, str>> + Send,
        place: impl Fn(RelationTupleKind, Option<TupleLocation>) -> Result<TupleLocation, E>
            + Send
            + Sync,
        input: &mut crate::image_io::AsyncImageInput<'_>,
    ) -> Result<bool, E>
    where
        E: From<crate::image_io::ImageIoError> + From<crate::memory::MemoryError>,
    {
        input.checkpoint().await?;
        let mut changed = self.relation.is_none();
        self.relation = Some(place(RelationTupleKind::Relation, self.relation)?);
        let mut count = 0;
        for name in attributes {
            input.checkpoint().await?;
            if let Some(address) = self.columns.get(name.as_ref()) {
                place(RelationTupleKind::Attribute, Some(*address))?;
            } else {
                let key = input.copy_text(&name).await?;
                self.columns
                    .insert_admitted_key_with(key, |_| place(RelationTupleKind::Attribute, None))?;
                changed = true;
            }
            count += 1;
        }
        if self.columns.len() != count {
            return Err(crate::image_io::ImageIoError::Invalid.into());
        }
        Ok(changed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundRelationSecurity {
    pub role_owner: RoleIdentity,
    /// Explicit null preserves the owner-only default ACL; an absent current field is invalid.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub acl: Option<Vec<BoundAclEntry<TablePrivileges>>>,
    pub column_acls: OwnedMap<String, Vec<BoundAclEntry<TablePrivileges>>>,
    /// Definition writes retain the positions of ACL replacements they compact.
    #[serde(default, skip_serializing_if = "RelationTupleLocations::is_empty")]
    pub tuple_locations: RelationTupleLocations,
    /// Loaded from independent ACL records, never embedded in a relation definition.
    #[serde(skip)]
    pub acl_revisions: RelationAclRevisions,
}

impl BoundRelationSecurity {
    pub fn owner(role_owner: RoleIdentity) -> Self {
        Self {
            role_owner,
            acl: None,
            column_acls: OwnedMap::new(),
            acl_revisions: RelationAclRevisions::default(),
            tuple_locations: RelationTupleLocations::default(),
        }
    }
}

/// Names are accepted only as an input to initial catalog restoration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyRelationSecurity {
    pub role_owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acl: Option<Vec<TableAclEntry>>,
    #[serde(default, skip_serializing_if = "OwnedMap::is_empty")]
    pub column_acls: OwnedMap<String, Vec<TableAclEntry>>,
}

impl LegacyRelationSecurity {
    pub fn owner(role_owner: impl Into<String>) -> Self {
        Self {
            role_owner: role_owner.into(),
            acl: None,
            column_acls: OwnedMap::new(),
        }
    }
}
