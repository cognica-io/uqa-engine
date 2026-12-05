//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A stored row can acquire its first address without an ACL write. ACL replacements and physical placements use the same key and compact with the relation declaration.

use super::{RelationACLTuple, TablePrivileges};
use crate::{
    read_control::StorageReadControl, CatalogFacade, StorageBackendError, StorageBackendResult,
};
use uqa_core::{
    catalog_acl::{BoundRelationSecurity, RelationTupleValues},
    catalog_role::BoundACLEntry,
    memory::{Budgeted, BudgetedVec, ProductionControl},
    RelationIdentity, TupleLocation,
};

const PLACEMENT: &str = "UQARP01:";

#[derive(Debug)]
pub enum StoredRelationTuple {
    ACL(RelationACLTuple),
    Position(TupleLocation),
}

impl StoredRelationTuple {
    fn position(bytes: &[u8]) -> StorageBackendResult<Option<TupleLocation>> {
        let Some(bytes) = bytes.strip_prefix(PLACEMENT.as_bytes()) else {
            return Ok(None);
        };
        if bytes.len() > b"[4294967294,32767]".len() {
            return Err(StorageBackendError::Other(
                "invalid catalog tuple placement".into(),
            ));
        }
        let position: TupleLocation = serde_json::from_slice(bytes)?;
        if position.block() == 0 {
            return Err(StorageBackendError::Other(
                "relation placement in the bootstrap block".into(),
            ));
        }
        Ok(Some(position))
    }

    pub(super) fn decode(bytes: &[u8]) -> StorageBackendResult<Self> {
        match Self::position(bytes)? {
            Some(position) => Ok(Self::Position(position)),
            None => RelationACLTuple::decode(bytes).map(Self::ACL),
        }
    }

    pub(crate) fn decode_with_control(
        bytes: &[u8],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Budgeted<Self>> {
        control.check()?;
        if let Some(position) = Self::position(bytes)? {
            return Ok(Budgeted::new(
                Self::Position(position),
                control.memory().empty_reservation(),
            ));
        }
        let (acl, memory) = RelationACLTuple::decode_with_control(bytes, control)?.into_parts();
        Ok(Budgeted::new(Self::ACL(acl), memory))
    }

    pub fn place_existing(
        acl: Option<&[BoundACLEntry<TablePrivileges>]>,
        revision: Option<[u8; 16]>,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Budgeted<Self>> {
        control.check()?;
        let Some(revision) = revision else {
            return Ok(Budgeted::new(
                Self::Position(location),
                control.memory().empty_reservation(),
            ));
        };
        let mut copied = BudgetedVec::new(control.memory());
        if let Some(entries) = acl {
            copied.reserve(entries.len())?;
            for entry in entries {
                control.check()?;
                copied.push(entry.clone())?;
            }
        }
        let (entries, memory) = copied.into_parts();
        let record = RelationACLTuple {
            format: 2,
            revision,
            location: Some(location),
            acl: acl.map(|_| entries),
        };
        record.validate()?;
        Ok(Budgeted::new(Self::ACL(record), memory))
    }

    pub fn persist(
        &self,
        catalog: &dyn CatalogFacade,
        relation: &RelationIdentity,
        column: Option<&str>,
    ) -> StorageBackendResult<()> {
        match self {
            Self::ACL(record) => catalog.save_relation_acl(relation, column, record),
            Self::Position(position) if catalog.transaction_model().is_versioned() => {
                let value = format!("{PLACEMENT}{}", serde_json::to_string(position)?);
                catalog.set_metadata(&super::key(relation, column), &value)
            }
            Self::Position(_) => {
                super::save_serialized(catalog, relation, |security| self.apply(column, security))
            }
        }
    }

    pub fn apply(
        &self,
        column: Option<&str>,
        security: &mut BoundRelationSecurity,
    ) -> StorageBackendResult<()> {
        match self {
            Self::ACL(record) => record.apply(column, security),
            Self::Position(position) => stamp(
                column,
                Some(*position),
                None,
                security,
                &ProductionControl::uncontrolled(),
            ),
        }
    }
}

pub(super) fn stamp(
    column: Option<&str>,
    location: Option<TupleLocation>,
    revision: Option<[u8; 16]>,
    security: &mut BoundRelationSecurity,
    control: &ProductionControl<'_>,
) -> StorageBackendResult<()> {
    set(&mut security.tuple_locations, column, location, control)?;
    if let Some(revision) = revision {
        set(&mut security.acl_revisions, column, Some(revision), control)?;
    }
    Ok(())
}

fn set<T: Copy>(
    values: &mut RelationTupleValues<T>,
    column: Option<&str>,
    value: Option<T>,
    control: &ProductionControl<'_>,
) -> StorageBackendResult<()> {
    let Some(column) = column else {
        values.relation = value;
        return Ok(());
    };
    if let Some(value) = value {
        if let Some(existing) = values.columns.get_mut(column) {
            *existing = value;
        } else {
            let (key, memory) = control.copy_text(column)?.into_parts();
            match memory {
                Some(memory) => {
                    values
                        .columns
                        .insert_admitted_key(Budgeted::new(key, memory), value)?;
                }
                None => {
                    values.columns.insert(key, value);
                }
            }
        }
    } else {
        values.columns.remove(column);
    }
    Ok(())
}
