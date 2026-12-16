//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `pg_init_privs` stores the ACL at the last package grant on a given address.
//! A later ordinary GRANT or REVOKE changes only the object's live ACL.

use super::ExtensionPublication;
use crate::{
    catalog::text_records,
    row_locks::{
        shared_objects::{CatalogTupleKey, SharedObjectLockSession},
        RelationLockMode,
    },
};
use std::collections::BTreeSet;
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    catalog::{
        dependencies::ObjectAddress,
        extensions::{ExtensionPrivileges, InitialPrivileges},
        security::default_acl::Entries,
        VirtualRelation,
    },
    SQLError,
};
use uqa_storage::{CatalogFacade, StorageBackendError, StorageBackendResult};

const PREFIX: &str = "uqa.initial_privileges.v1:";

fn metadata_key(address: ObjectAddress) -> String {
    format!(
        "{PREFIX}{}:{}:{}",
        address.class_id, address.object_id, address.sub_id
    )
}

fn decode(
    registry: &mut InitialPrivileges,
    name: &str,
    text: &str,
    control: &ProductionControl<'_>,
) -> StorageBackendResult<()> {
    let invalid = || StorageBackendError::Other("invalid initial privilege address".into());
    let (class, suffix) = name
        .strip_prefix(PREFIX)
        .and_then(|key| key.split_once(':'))
        .ok_or_else(invalid)?;
    let (object, number) = suffix.split_once(':').ok_or_else(invalid)?;
    let key = ObjectAddress {
        class_id: text_records::claim_oid(class).ok_or_else(invalid)?,
        object_id: text_records::claim_oid(object).ok_or_else(invalid)?,
        sub_id: number.parse().map_err(|_| invalid())?,
    };
    if metadata_key(key) != name {
        return Err(invalid());
    }
    registry
        .read_privileges(key, text, control)
        .map_err(|err| StorageBackendError::backend("initial privileges", err))
}

text_records::address_records!(
    InitialPrivileges,
    InitialPrivilegeInput,
    "initial privileges"
);

pub(crate) fn change(
    registry: &dyn ExtensionPublication,
    locks: &dyn SharedObjectLockSession,
    keys: &BTreeSet<ObjectAddress>,
    mut update: impl FnMut(ObjectAddress, Option<&Entries>) -> Result<Option<Entries>, SQLError>,
) -> Result<(), SQLError> {
    if keys.is_empty() {
        return Ok(());
    }
    for &object in keys {
        let tuple = CatalogTupleKey::object_address(VirtualRelation::PgInitPrivs, object);
        locks
            .acquire_shared_catalog(tuple.lock(), RelationLockMode::AccessExclusive)?
            .retain();
    }
    locks.refresh_shared_catalog()?;
    let mut next = registry.initial_privileges();
    let storage = registry.named_tuple_storage();
    let mut changed = false;
    for &object in keys {
        let prior = next.get(&object).map(|row| &row.acl);
        let acl = update(object, prior)?;
        if acl.as_ref() == prior {
            continue;
        }
        if let Some(session) = &storage {
            let key = metadata_key(object);
            let result = if let Some(entries) = &acl {
                let record = serde_json::to_string(entries).map_err(|e| {
                    SQLError::Internal(format!("serialize initial privileges: {e}"))
                })?;
                session.catalog.set_metadata(&key, &record)
            } else {
                session.catalog.delete_metadata(&key)
            };
            result.map_err(|err| {
                uqa_sql::catalog::errors::storage_error("persist initial privileges", &err)
            })?;
        }
        if let Some(acl) = acl {
            next.insert(object, ExtensionPrivileges { acl })?;
        } else {
            next.remove(&object)?;
        }
        changed = true;
    }
    if changed {
        registry.publish_initial_privileges(next);
    }
    Ok(())
}

pub(crate) fn remove(
    registry: &dyn ExtensionPublication,
    locks: &dyn SharedObjectLockSession,
    objects: impl Iterator<Item = ObjectAddress>,
) -> Result<(), SQLError> {
    let current = registry.initial_privileges();
    if current.is_empty() {
        return Ok(());
    }
    let dropped: BTreeSet<_> = objects.collect();
    let keys = current
        .keys()
        .copied()
        .filter(|k| dropped.contains(k) || dropped.contains(&k.whole_object()))
        .collect();
    change(registry, locks, &keys, |_, _| Ok(None))
}

/// A command records the identities it actually selected, including GRANT
/// when the live ACL already contains the requested rights.
#[derive(Default)]
pub struct GrantTargets {
    active: bool,
    pub(crate) objects: BTreeSet<ObjectAddress>,
    pub(crate) relations: BTreeSet<(uqa_core::RelationIdentity, Option<String>)>,
}
impl GrantTargets {
    pub(super) fn new(active: bool) -> Self {
        Self {
            active,
            ..Self::default()
        }
    }
    pub(super) fn is_empty(&self) -> bool {
        self.objects.is_empty() && self.relations.is_empty()
    }
    pub(crate) fn object(&mut self, object: ObjectAddress) {
        if self.active {
            self.objects.insert(object);
        }
    }
    pub(crate) fn relation(&mut self, relation: &uqa_core::RelationIdentity, column: Option<&str>) {
        if self.active {
            self.relations
                .insert((relation.clone(), column.map(str::to_owned)));
        }
    }
    pub fn publish(
        &self,
        catalog: &crate::catalog::context::CatalogContext<'_>,
        registry: &dyn ExtensionPublication,
        locks: &dyn SharedObjectLockSession,
    ) -> Result<(), SQLError> {
        crate::catalog::projection::ExtensionSnapshot::publish_grants(
            catalog, self, registry, locks,
        )
    }
}
