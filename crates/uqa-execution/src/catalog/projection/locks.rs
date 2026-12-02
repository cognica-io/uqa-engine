//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project the lock manager snapshot into the row type shared by `pg_locks` and `pg_lock_status()`.

use crate::catalog::context::CatalogContext;
use crate::row_locks::{LockTarget, TransactionLockId};
use std::collections::HashMap;
use uqa_core::{TemporalValue, Value};
use uqa_sql::catalog::DATABASE_OID;
use uqa_sql::SQLError;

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
    let mut rows = Vec::with_capacity(locks.len());
    for lock in locks {
        let mut page = Value::Null;
        let mut tuple = Value::Null;
        let mut database = Value::Null;
        let mut relation = Value::Null;
        let mut virtual_xid = Value::Null;
        let mut xid = Value::Null;
        let mut class = Value::Null;
        let mut object = Value::Null;
        let mut sub_id = Value::Null;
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
            LockTarget::CatalogTuple { relation: oid, .. } => {
                database = Value::Int(DATABASE_OID);
                relation = Value::Int(i64::from(*oid));
                "tuple"
            }
            LockTarget::Relation(_) | LockTarget::Index(_) => continue,
            LockTarget::RelationOid(oid) => {
                let db = crate::row_locks::relation_database(*oid);
                relation = Value::Int(i64::from(*oid));
                database = Value::Int(db);
                "relation"
            }
            LockTarget::SharedObject {
                class: class_id,
                oid,
            } => {
                database = Value::Int(crate::row_locks::relation_database(*class_id));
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
            Value::Bool(lock.fastpath),
            lock.wait_started.map_or(Value::Null, |micros| {
                Value::Temporal(TemporalValue::TimestampTz {
                    postgres_micros: micros - uqa_core::POSTGRES_EPOCH_MICROS,
                })
            }),
        ]);
    }
    Ok(rows)
}
