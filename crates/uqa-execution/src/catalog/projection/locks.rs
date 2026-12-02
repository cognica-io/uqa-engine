//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project the lock manager snapshot into the row type shared by `pg_locks` and `pg_lock_status()`.

use super::{pg_catalog, resolved_relation_dependency_with_control};
use crate::catalog::{context::CatalogContext, CatalogReadView, RelationNameResolution};
use crate::row_locks::{LockTarget, TransactionLockId};
use std::collections::HashMap;
use uqa_core::{memory::ProductionControl, TemporalValue, Value};
use uqa_sql::catalog::{index::system::SystemKey, VirtualRelation, DATABASE_OID};
use uqa_sql::SQLError;

fn shared_relation(oid: i64) -> bool {
    VirtualRelation::ALL
        .iter()
        .any(|relation| relation.oid() == oid && relation.is_shared_catalog())
        || SystemKey::ALL
            .iter()
            .any(|key| key.index_oid == oid && key.relation.is_shared_catalog())
}

fn relation_oid(
    target: &LockTarget,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<Option<i64>, SQLError> {
    match target {
        LockTarget::Relation(name) => resolved_relation_dependency_with_control(
            catalog,
            resolution,
            name,
            &ProductionControl::uncontrolled(),
        )
        .map(|oid| oid.map(i64::from)),
        LockTarget::Index(id) => Ok(pg_catalog::catalog_index_relations(catalog, resolution)?
            .iter()
            .find_map(|index| {
                let object = &index.definition.catalog.as_ref()?.identity;
                (object.object_id == *id).then_some(object.oid)
            })),
        _ => Ok(None),
    }
}

/// The ordered output parameters of one lock status record, shared by the view and the set-returning function.
pub type LockStatusValues = [Value; uqa_sql::catalog::lock_status::NAMES.len()];

pub(super) fn rows(context: &CatalogContext<'_>) -> Result<Vec<uqa_sql::ResultRow>, SQLError> {
    Ok(lock_status_values(context)?
        .into_iter()
        .map(|values| {
            super::helpers::rows::row(
                uqa_sql::catalog::lock_status::NAMES
                    .iter()
                    .copied()
                    .zip(values),
            )
        })
        .collect())
}

pub fn lock_status_values(context: &CatalogContext<'_>) -> Result<Vec<LockStatusValues>, SQLError> {
    let locks = context.locks.observed_locks()?;
    let virtual_by_pid: HashMap<_, _> = locks
        .iter()
        .filter_map(|lock| match lock.target {
            LockTarget::Transaction(TransactionLockId::Virtual(id)) => Some((lock.pid, id)),
            _ => None,
        })
        .collect();
    let catalog = context.catalog_read_view();
    let catalog = catalog.metadata_view();
    let mut resolution = context.session.relation_name_resolution();
    resolution.set_lookup_mode(crate::catalog::RelationLookupMode::Bound);
    let mut oids = HashMap::new();
    let mut rows = Vec::with_capacity(locks.len());
    for lock in locks {
        let mut page = Value::Null;
        let mut tuple = Value::Null;
        let (
            mut database,
            mut relation,
            mut virtual_xid,
            mut xid,
            mut class,
            mut object,
            mut sub_id,
        ) = (
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
        );
        let mut fastpath = lock.fastpath;
        let kind = match &lock.target {
            LockTarget::Transaction(TransactionLockId::Virtual(id)) => {
                virtual_xid = Value::Str(id.to_string());
                "virtualxid"
            }
            LockTarget::Transaction(TransactionLockId::Assigned(id)) => {
                xid = Value::Int(i64::from(*id));
                "transactionid"
            }
            LockTarget::Tuple(tag) => {
                database = Value::Int(DATABASE_OID);
                relation = Value::Int(i64::from(tag.relation));
                page = Value::Int(i64::from(tag.location.block().cast_signed()));
                tuple = Value::Int(i64::from(tag.location.offset()));
                "tuple"
            }
            LockTarget::Relation(_) | LockTarget::Index(_) => {
                let cached = match oids.entry(lock.target.clone()) {
                    std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        *entry.insert(relation_oid(&lock.target, &catalog, &resolution)?)
                    }
                };
                let Some(oid) = cached else { continue };
                let shared = shared_relation(oid);
                relation = Value::Int(oid);
                database = Value::Int(if shared { 0 } else { DATABASE_OID });
                fastpath &= !shared;
                "relation"
            }
            LockTarget::SharedObject {
                class: class_id,
                oid,
            } => {
                database = Value::Int(if shared_relation(i64::from(*class_id)) {
                    0
                } else {
                    DATABASE_OID
                });
                class = Value::Int(i64::from(*class_id));
                object = Value::Int(i64::from(*oid));
                sub_id = Value::Int(0);
                "object"
            }
        };
        rows.push([
            Value::Str(kind.into()),
            database,
            relation,
            page,
            tuple,
            virtual_xid,
            xid,
            class,
            object,
            sub_id,
            virtual_by_pid
                .get(&lock.pid)
                .map_or(Value::Null, |id| Value::Str(id.to_string())),
            Value::Int(i64::from(lock.pid)),
            Value::Str(lock.mode.sql_name().into()),
            Value::Bool(lock.wait_started.is_none()),
            Value::Bool(fastpath),
            lock.wait_started.map_or(Value::Null, |micros| {
                Value::Temporal(TemporalValue::TimestampTz {
                    postgres_micros: micros - uqa_core::POSTGRES_EPOCH_MICROS,
                })
            }),
        ]);
    }
    Ok(rows)
}
