//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Live sequence introspection, authorization, temporary-session visibility, and result records.

use super::{
    context::CatalogContext,
    projection::{regclass_catalog_kind_by_oid, resolve_regclass_oid},
    security::{roles::persistence::RoleCatalogSnapshot, SequenceSecurity},
    sequence::{snapshot::SequenceSnapshotSource, SequenceState},
};
use uqa_core::{RelationIdentity, Value};
use uqa_sql::{
    ast::RelationPersistence,
    catalog::sequence_functions::{
        serial_sequence_owner, strict_sequence_oid, strict_sequence_regclass_oid,
    },
    schema::sequences::ownership::SequenceOwnerCatalog,
    SQLError,
};
use uqa_storage::StorageBackendResult;

/// Live complete sequence registry inputs for definition publication and ownership checks.
pub trait SequenceIntrospectionCatalog {
    fn refresh_sequences(&self) -> StorageBackendResult<()>;
    fn registry(&self) -> super::sequence::registry::SequenceCatalogRead<'_>;
    fn sequence_state(&self, relation: &RelationIdentity) -> Option<SequenceState> {
        self.registry().state(relation).copied()
    }
    fn sequence_persistence(&self, relation: &RelationIdentity) -> Option<RelationPersistence> {
        self.registry().persistence(relation)
    }
}

pub struct SequenceIntrospectionContext<'a> {
    pub catalog: CatalogContext<'a>,
    pub snapshots: &'a dyn SequenceSnapshotSource,
    pub owners: &'a dyn SequenceOwnerCatalog,
}

struct IntrospectionSequence {
    identity: uqa_core::catalog_identity::CatalogObjectIdentity,
    relation: RelationIdentity,
    state: SequenceState,
    security: SequenceSecurity,
    persistence: RelationPersistence,
    authority: RoleCatalogSnapshot,
}

impl SequenceIntrospectionContext<'_> {
    pub fn pg_get_serial_sequence_value(&self, arguments: &[Value]) -> Result<Value, SQLError> {
        let Some(owner_column) = serial_sequence_owner(self.owners, arguments)? else {
            return Ok(Value::Null);
        };
        let snapshot = self.snapshots.sequence_read_snapshot().map_err(|error| {
            crate::storage_errors::storage_error("load sequence ownership catalog", &error)
        })?;
        let sequence = snapshot
            .catalog
            .states()
            .find(|(_, state)| {
                state.owner.is_some_and(|owner| {
                    owner.table_object_id == owner_column.table_object_id
                        && owner.column_object_id == owner_column.column_object_id
                })
            })
            .map(|(relation, _)| relation.qualified_name());
        Ok(sequence.map_or(Value::Null, Value::Str))
    }

    pub fn pg_sequence_parameters_value(&self, arguments: &[Value]) -> Result<Value, SQLError> {
        let Some(oid) = strict_sequence_oid("pg_sequence_parameters", arguments)? else {
            return Ok(Value::Null);
        };
        let sequence = match read_sequence(self.snapshots, oid)? {
            Some(sequence) => sequence,
            None if regclass_catalog_kind_by_oid(&self.catalog, oid)?.is_some() => {
                return Err(SQLError::Routine {
                    sqlstate: "XX000".into(),
                    message: format!("cache lookup failed for sequence {oid}"),
                });
            }
            None => {
                return Err(SQLError::Routine {
                    sqlstate: "42P01".into(),
                    message: format!("relation with OID {oid} does not exist"),
                });
            }
        };
        self.ensure_sequence_introspection_privilege(&sequence, SequenceAccess::Any)?;
        let state = sequence.state;
        Ok(Value::Record(
            vec![
                ("start_value".into(), Value::Int(state.start)),
                ("minimum_value".into(), Value::Int(state.min_value)),
                ("maximum_value".into(), Value::Int(state.max_value)),
                ("increment".into(), Value::Int(state.increment)),
                ("cycle_option".into(), Value::Bool(state.cycle)),
                ("cache_size".into(), Value::Int(state.cache_size)),
                (
                    "data_type".into(),
                    Value::Int(uqa_sql::catalog::type_metadata::pg_type_oid(
                        &state.data_type.column_type(),
                    )),
                ),
            ]
            .into(),
        ))
    }

    pub fn pg_get_sequence_data_value(&self, arguments: &[Value]) -> Result<Value, SQLError> {
        let Some(oid) = self.strict_sequence_regclass_oid("pg_get_sequence_data", arguments)?
        else {
            return Ok(Value::Null);
        };
        let Some(sequence) = read_sequence(self.snapshots, oid)? else {
            return Ok(null_sequence_data());
        };
        if self.sequence_is_from_other_temporary_session(&sequence)
            || !self.sequence_introspection_privilege(&sequence, SequenceAccess::Select)
        {
            return Ok(null_sequence_data());
        }
        self.catalog
            .session
            .sequence_position_read(sequence.identity)?;
        Ok(Value::Record(
            vec![
                ("last_value".into(), Value::Int(sequence.state.current)),
                ("is_called".into(), Value::Bool(sequence.state.called)),
            ]
            .into(),
        ))
    }

    pub fn pg_sequence_last_value_value(&self, arguments: &[Value]) -> Result<Value, SQLError> {
        let Some(oid) = self.strict_sequence_regclass_oid("pg_sequence_last_value", arguments)?
        else {
            return Ok(Value::Null);
        };
        let Some(sequence) = read_sequence(self.snapshots, oid)? else {
            return if regclass_catalog_kind_by_oid(&self.catalog, oid)?.is_some() {
                Err(SQLError::Routine {
                    sqlstate: "42809".into(),
                    message: format!("cannot open relation with OID {oid}"),
                })
            } else {
                Err(SQLError::Routine {
                    sqlstate: "42P01".into(),
                    message: format!("could not open relation with OID {oid}"),
                })
            };
        };
        if self.sequence_is_from_other_temporary_session(&sequence)
            || !self.sequence_introspection_privilege(&sequence, SequenceAccess::ReadValue)
        {
            return Ok(Value::Null);
        }
        self.catalog
            .session
            .sequence_position_read(sequence.identity)?;
        Ok(if sequence.state.called {
            Value::Int(sequence.state.current)
        } else {
            Value::Null
        })
    }

    fn strict_sequence_regclass_oid(
        &self,
        function: &str,
        arguments: &[Value],
    ) -> Result<Option<i64>, SQLError> {
        strict_sequence_regclass_oid(function, arguments, &mut |name| {
            resolve_regclass_oid(&self.catalog, name)
        })
    }

    fn sequence_is_from_other_temporary_session(&self, sequence: &IntrospectionSequence) -> bool {
        sequence.persistence == RelationPersistence::Temporary
            && sequence.relation.schema != self.catalog.session.temporary_schema_name()
    }

    fn sequence_introspection_privilege(
        &self,
        sequence: &IntrospectionSequence,
        access: SequenceAccess,
    ) -> bool {
        let current_user = self.catalog.current_role();
        let roles = &sequence.authority.roles;
        let memberships = &sequence.authority;
        match access {
            SequenceAccess::Any => super::security::sequence::role_has_any_sequence_privilege(
                &sequence.security,
                &current_user,
                roles,
                memberships,
            ),
            SequenceAccess::Select => super::security::sequence::role_can_select_sequence(
                &sequence.security,
                &current_user,
                roles,
                memberships,
            ),
            SequenceAccess::ReadValue => super::security::sequence::role_can_read_sequence_value(
                &sequence.security,
                &current_user,
                roles,
                memberships,
            ),
        }
    }

    fn ensure_sequence_introspection_privilege(
        &self,
        sequence: &IntrospectionSequence,
        access: SequenceAccess,
    ) -> Result<(), SQLError> {
        if self.sequence_introspection_privilege(sequence, access) {
            return Ok(());
        }
        Err(SQLError::Routine {
            sqlstate: "42501".into(),
            message: format!("permission denied for sequence {}", sequence.relation.name),
        })
    }
}

#[derive(Clone, Copy)]
enum SequenceAccess {
    Any,
    Select,
    ReadValue,
}

fn null_sequence_data() -> Value {
    Value::Record(
        vec![
            ("last_value".into(), Value::Null),
            ("is_called".into(), Value::Null),
        ]
        .into(),
    )
}

fn read_sequence(
    catalog: &dyn SequenceSnapshotSource,
    oid: i64,
) -> Result<Option<IntrospectionSequence>, SQLError> {
    let snapshot = catalog.sequence_read_snapshot().map_err(|error| {
        crate::storage_errors::storage_error("load sequences for introspection", &error)
    })?;
    let Some(relation) = snapshot.relation_with_oid(oid) else {
        return Ok(None);
    };
    let record = snapshot.catalog.get(&relation).ok_or_else(|| {
        SQLError::Internal(format!(
            "sequence `{}` disappeared",
            relation.qualified_name()
        ))
    })?;
    let identity = snapshot.catalog.catalog_identity(record.object_id);
    let position = catalog
        .sequence_position(record.state.position_key(record.object_id))
        .map_err(|error| crate::storage_errors::storage_error("read sequence position", &error))?;
    let state = record.state.at_position(position);
    let security = snapshot
        .catalog
        .security()
        .get(&relation)
        .cloned()
        .ok_or_else(|| {
            SQLError::Internal(format!(
                "sequence `{}` has no security metadata",
                relation.qualified_name()
            ))
        })?;
    let security = security
        .resolve(&snapshot.roles.roles)
        .map_err(SQLError::Internal)?;
    let persistence = snapshot.catalog.persistence(&relation).unwrap_or_default();
    Ok(Some(IntrospectionSequence {
        identity,
        relation,
        state,
        security,
        persistence,
        authority: snapshot.roles,
    }))
}

#[cfg(test)]
mod tests;

pub mod ownership;
