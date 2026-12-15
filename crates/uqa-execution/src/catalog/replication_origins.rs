//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared origin identities are allocated under the catalog relation lock.
//! The name index and the catalog tuple participate in the calling transaction.

pub mod persistence;
pub mod progress;

use super::named_tuples;
use crate::row_locks::{
    binding::{acquire_relation, RelationDefinitionSession},
    shared_objects::{SharedCatalogLock, SharedObjectLockSession},
    RelationLockMode,
};
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::{
    catalog::{
        dependencies::REPLICATION_ORIGIN_CLASS,
        replication_origins::{ReplicationOriginID, ReplicationOrigins, ORIGIN_NAME_INDEX},
        VirtualRelation,
    },
    SQLError,
};

pub trait OriginRegistry:
    super::NamedTupleStorage + RelationDefinitionSession + SharedObjectLockSession
{
    fn origin_progress(&self) -> progress::Progress<'_>;
    fn with_origin_drop_wait<T>(&self, wait: impl FnOnce() -> T) -> T;
    fn origins(&self) -> ReplicationOrigins;
    fn publish_origins(&self, next: ReplicationOrigins);
}

pub enum OriginChange {
    Create,
    Drop,
}

#[derive(Clone, Copy)]
enum OriginTarget {
    Standalone,
    Subscription,
}

fn lock_origin(
    registry: &impl OriginRegistry,
    id: ReplicationOriginID,
    mode: RelationLockMode,
) -> Result<crate::row_locks::ScopedRelationLock<'_>, SQLError> {
    let guard = registry.acquire_shared_catalog(
        SharedCatalogLock::Object {
            class_id: REPLICATION_ORIGIN_CLASS,
            oid: id.oid().get(),
        },
        mode,
    )?;
    registry.refresh_shared_catalog()?;
    Ok(guard)
}

fn missing(name: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42704".into(),
        message: format!("replication origin \"{name}\" does not exist"),
    }
}

fn lock_catalog(
    registry: &impl OriginRegistry,
    mode: RelationLockMode,
) -> Result<crate::row_locks::ScopedRelationLock<'_>, SQLError> {
    let guard = acquire_relation(
        registry,
        &VirtualRelation::PgReplicationOrigin.qualified_name(),
        mode,
        false,
    )?;
    registry.refresh_shared_catalog()?;
    Ok(guard)
}

impl OriginChange {
    pub fn apply(
        self,
        registry: &impl OriginRegistry,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Value, SQLError> {
        if matches!(self, Self::Create) {
            ReplicationOriginID::validate_creation(name)?;
        }
        self.modify(registry, name, OriginTarget::Standalone, control)
    }

    /// Subscription origins occupy the reserved namespace. The original
    /// origin may have already been removed with `pg_replication_origin_drop`.
    pub(super) fn subscription(
        self,
        registry: &impl OriginRegistry,
        oid: std::num::NonZeroU32,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        self.modify(
            registry,
            &ReplicationOriginID::subscription_name(oid),
            OriginTarget::Subscription,
            control,
        )
        .map(drop)
    }

    fn modify(
        self,
        registry: &impl OriginRegistry,
        name: &str,
        target: OriginTarget,
        control: &ProductionControl<'_>,
    ) -> Result<Value, SQLError> {
        control.check()?;
        let mode = match self {
            Self::Create => RelationLockMode::Exclusive,
            Self::Drop => RelationLockMode::RowExclusive,
        };
        let absent = || {
            if matches!(target, OriginTarget::Subscription) {
                Ok(Value::Void)
            } else {
                Err(missing(name))
            }
        };
        let _relation = lock_catalog(registry, mode)?;
        let previous = match self {
            Self::Create => None,
            Self::Drop => {
                let Some(id) = registry.origins().get(name).copied() else {
                    return absent();
                };
                lock_origin(registry, id, RelationLockMode::AccessExclusive)?.retain();
                Some(id)
            }
        };
        registry.prepare_definition_write()?;
        let current = registry.origins();
        let (next, result) = match previous {
            Some(id) => {
                if current.get(name) != Some(&id) {
                    return absent();
                }
                registry.origin_progress().retire(registry, id, target)?;
                (
                    named_tuples::changed(
                        current,
                        registry.named_tuple_storage(),
                        Some(name),
                        None,
                    )?,
                    Value::Void,
                )
            }
            None => {
                if current.get(name).is_some() {
                    return Err(named_tuples::duplicate(
                        ORIGIN_NAME_INDEX,
                        format!("Key (roname)=({name}) already exists."),
                    ));
                }
                let id = current
                    .first_available(control)?
                    .ok_or_else(|| SQLError::Routine {
                        sqlstate: "54000".into(),
                        message: "could not find free replication origin ID".into(),
                    })?;
                (
                    named_tuples::changed(
                        current,
                        registry.named_tuple_storage(),
                        None,
                        Some((name, id)),
                    )?,
                    Value::Int(i64::from(id.oid().get())),
                )
            }
        };
        registry.publish_origins(next);
        Ok(result)
    }
}
