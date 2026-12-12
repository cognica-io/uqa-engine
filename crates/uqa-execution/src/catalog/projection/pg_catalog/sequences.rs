//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Sequence catalog projection.

use uqa_core::Value;
use uqa_sql::catalog::type_metadata::pg_type_oid;
use uqa_sql::schema::sequences::definition::SequenceDefinition;
use uqa_sql::{ResultRow, SQLError};

use crate::catalog::services::CatalogSession;
use crate::catalog::CatalogReadView;

use super::super::helpers::rows::{bool_value, row, str_value};
use super::super::{ag_catalog::visit_age_sequences, helpers::oids::current_user_name};

pub(in crate::catalog::projection) fn visit_sequence_definitions(
    catalog: &CatalogReadView,
    mut visit: impl FnMut(i64, &str, &str, SequenceDefinition) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    for (relation, record) in catalog.snapshot().definitions.sequences.iter() {
        visit(
            catalog.sequence_catalog_oid(&record.object_id),
            &relation.schema,
            &relation.name,
            record.state.definition(),
        )?;
    }
    visit_age_sequences(catalog, |sequence| {
        visit(
            sequence.oid(catalog),
            sequence.graph,
            &sequence.name(),
            sequence.definition(),
        )
    })
}

pub fn build_pg_sequence(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let mut rows = Vec::new();
    visit_sequence_definitions(catalog, |oid, _, _, definition| {
        rows.push(sequence_row(oid, definition));
        Ok(())
    })?;
    Ok(rows)
}

fn sequence_row(oid: i64, definition: SequenceDefinition) -> ResultRow {
    row([
        ("seqrelid", Value::Int(oid)),
        (
            "seqtypid",
            Value::Int(pg_type_oid(&definition.data_type.column_type())),
        ),
        ("seqstart", Value::Int(definition.start)),
        ("seqincrement", Value::Int(definition.increment)),
        ("seqmax", Value::Int(definition.max_value)),
        ("seqmin", Value::Int(definition.min_value)),
        ("seqcache", Value::Int(definition.cache_size)),
        ("seqcycle", bool_value(definition.cycle)),
    ])
}

pub fn build_pg_sequences(
    catalog: &CatalogReadView,
    session: &dyn CatalogSession,
) -> Result<Vec<ResultRow>, SQLError> {
    let temporary_schema = session.temporary_schema_name();
    let current_user = session.current_role();
    let mut rows = catalog
        .sequence_states()?
        .into_iter()
        .filter(|(sequence, persistence)| {
            *persistence != uqa_sql::ast::RelationPersistence::Temporary
                || sequence.relation.schema == temporary_schema
        })
        .map(|(sequence, _)| {
            let last = if catalog.sequence_value_is_readable_to(&sequence.security, &current_user) {
                session.sequence_position_read(sequence.identity)?;
                sequence.state.called.then_some(sequence.state.current)
            } else {
                None
            };
            Ok(sequence_view_row(
                sequence.relation.schema,
                sequence.relation.name,
                sequence.security.role_owner,
                sequence.state.definition(),
                last,
            ))
        })
        .collect::<Result<Vec<_>, SQLError>>()?;
    visit_age_sequences(catalog, |sequence| {
        rows.push(sequence_view_row(
            sequence.graph,
            sequence.name(),
            current_user_name(),
            sequence.definition(),
            sequence.last_value(catalog)?,
        ));
        Ok(())
    })?;
    Ok(rows)
}

fn sequence_view_row(
    schema: impl Into<String>,
    name: impl Into<String>,
    owner: impl Into<String>,
    definition: SequenceDefinition,
    last: Option<i64>,
) -> ResultRow {
    row([
        ("schemaname", str_value(schema)),
        ("sequencename", str_value(name)),
        ("sequenceowner", str_value(owner)),
        (
            "data_type",
            Value::Int(pg_type_oid(&definition.data_type.column_type())),
        ),
        ("start_value", Value::Int(definition.start)),
        ("min_value", Value::Int(definition.min_value)),
        ("max_value", Value::Int(definition.max_value)),
        ("increment_by", Value::Int(definition.increment)),
        ("cycle", bool_value(definition.cycle)),
        ("cache_size", Value::Int(definition.cache_size)),
        ("last_value", last.map_or(Value::Null, Value::Int)),
    ])
}
