//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scored retrieval over ordinary-inheritance and partition hierarchies.

use std::collections::BTreeSet;
use std::sync::Arc;

mod source;
#[cfg(test)]
mod tests;

use super::{retrieval::DirectVectorRetrieval, TableRetrievalContext};
use crate::query::{
    block::context::RetrievalOutput,
    local_table::{table_lock_origin, SharedLockOrigin},
    scored_input::{ScoredDocumentSource, ScoredInput, ScoredSourceAttributes},
    source_projection::qualify_source_operator_with_columns,
    CTEScope,
};
use crate::row_locks::recheck::RecheckDoc;
use crate::PhysicalOperator;
use uqa_core::ScoredEntry;
use uqa_operators::RelevantSampleSplit;
use uqa_sql::{
    plan::{
        source_projection::{ColumnPrune, SourceProjection},
        SourcePlan,
    },
    schema::columns::SystemAttribute,
    SQLError, SQLParam, ScalarExpr,
};

struct PhysicalRetrieval {
    output: RetrievalOutput,
    table_name: String,
    entries: Vec<ScoredEntry>,
    lock_origin: Option<SharedLockOrigin>,
    recheck_pins: Option<Arc<Vec<RecheckDoc>>>,
}

#[expect(
    clippy::too_many_lines,
    reason = "preserves source schema and row identity"
)]
pub fn build_hierarchy_retrieval_operator<'a, S: Clone>(
    context: TableRetrievalContext<'a>,
    source: &SourcePlan,
    qualifier: &str,
    predicate: &ScalarExpr,
    params: &'a [SQLParam],
    ctes: &CTEScope<S>,
    prune: Option<&ColumnPrune>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    let SourcePlan::Table {
        name: logical_table,
        column_aliases,
        bound_columns,
        include_descendants,
        ..
    } = source
    else {
        return Err(SQLError::Internal(
            "hierarchy retrieval requires a table source".into(),
        ));
    };
    let catalog = ctes.catalog_read_view()?;
    let resolution = ctes.relation_name_resolution()?;
    let physical_columns = uqa_sql::semantics::bound_source_column_names(
        catalog
            .table_resolved(&resolution, logical_table)?
            .ok_or_else(|| SQLError::UnknownTable(logical_table.clone()))?
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>(),
        bound_columns.as_deref(),
    )?;
    let mut physical_predicate = predicate.clone();
    uqa_sql::plan::rewrite_scalar_expression(&mut physical_predicate, &mut |expression| {
        let column = match expression {
            ScalarExpr::Column(column) | ScalarExpr::QualifiedColumn { column, .. } => column,
            _ => return,
        };
        if let Some((position, _)) = column_aliases
            .iter()
            .enumerate()
            .find(|(_, alias)| alias.eq_ignore_ascii_case(column))
        {
            if let Some(physical) = physical_columns.get(position) {
                column.rename(physical);
            }
        }
    });
    let predicate = &physical_predicate;
    let direct_vector = context
        .retrieval
        .direct_vector_retrieval(predicate, params)?;
    let table_names =
        catalog.hierarchy_scan_tables(&resolution, logical_table, *include_descendants)?;
    let projection = prune.and_then(|projections| projections.get(qualifier));
    let output = if projection.is_some_and(SourceProjection::membership_only) {
        RetrievalOutput::Membership
    } else {
        RetrievalOutput::CompleteScores
    };
    let mut physical = Vec::with_capacity(table_names.len());
    for table_name in table_names {
        let lock_origin = table_lock_origin(
            &catalog,
            &resolution,
            &table_name,
            qualifier,
            ctes.lock_identities.emit,
        )?;
        let recheck_pins = lock_origin
            .as_ref()
            .and_then(|(origin_qualifier, storage_name)| {
                ctes.recheck_docs_for_scan(origin_qualifier, storage_name)
            });
        physical.push(PhysicalRetrieval {
            output,
            table_name,
            entries: Vec::new(),
            lock_origin,
            recheck_pins,
        });
    }

    let mut columns = physical_columns;
    if let Some(wanted) = projection {
        for attr in SystemAttribute::ROW_ATTRIBUTES {
            if wanted.requested_columns().any(|field| field == attr.name()) {
                columns.push(attr.name().into());
            }
        }
    }
    let metadata = projection
        .map(SourceProjection::metadata)
        .unwrap_or_default();
    let score_column = uqa_sql::ast::InternalRelationId::allocate().column(0);
    let mut sources = Vec::with_capacity(physical.len());
    for retrieval in &physical {
        let table = context.tables.table(&retrieval.table_name)?;
        sources.push(
            ScoredDocumentSource::new_configured(
                &retrieval.table_name,
                table,
                ScoredInput::entries(Vec::new(), true),
                columns.clone(),
                None,
                None,
                ScoredSourceAttributes::for_scan(
                    Some(score_column),
                    metadata,
                    context.tables.generated_catalog(),
                ),
            )
            .with_serializable_read(context.tables.serializable_read(&retrieval.table_name)?)
            .with_table_oid(crate::catalog::projection::snapshot_table_relation_oid(
                &catalog,
                &resolution,
                &retrieval.table_name,
            )?)
            .with_lock_origin(retrieval.lock_origin.clone()),
        );
    }
    let schema = sources
        .first()
        .and_then(crate::RowSource::physical_schema)
        .cloned()
        .ok_or_else(|| {
            SQLError::Internal("retrieval hierarchy has no physical row schema".into())
        })?;
    let scan: Box<dyn PhysicalOperator + 'a> = Box::new(source::deferred(
        context.retrieval,
        physical,
        direct_vector,
        physical_predicate,
        params,
        sources,
        schema,
    ));
    let source_columns = scan.schema().to_vec();
    Ok(qualify_source_operator_with_columns(
        scan,
        &source_columns,
        qualifier,
        prune,
        column_aliases,
        ctes.lock_identities.emit,
    ))
}

fn retain_global_top_k(physical: &mut [PhysicalRetrieval], top_k: usize) {
    let mut ranked = physical
        .iter()
        .enumerate()
        .flat_map(|(table_position, retrieval)| {
            retrieval
                .entries
                .iter()
                .enumerate()
                .map(move |(entry_position, entry)| {
                    (table_position, entry_position, entry.doc_id, entry.score)
                })
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| {
        right
            .3
            .total_cmp(&left.3)
            .then_with(|| left.0.cmp(&right.0))
            .then_with(|| left.2.cmp(&right.2))
    });
    ranked.truncate(top_k);
    let retained = ranked
        .into_iter()
        .map(|(table_position, entry_position, _, _)| (table_position, entry_position))
        .collect::<BTreeSet<_>>();
    for (table_position, retrieval) in physical.iter_mut().enumerate() {
        let mut entry_position = 0usize;
        retrieval.entries.retain(|_| {
            let keep = retained.contains(&(table_position, entry_position));
            entry_position += 1;
            keep
        });
    }
}

fn calibrate_global_vector_pool(
    physical: &mut [PhysicalRetrieval],
    threshold: Option<f64>,
) -> Result<(), SQLError> {
    let distances = physical
        .iter()
        .flat_map(|retrieval| retrieval.entries.iter())
        .map(|entry| 1.0 - entry.score)
        .collect::<Vec<_>>();
    let transform =
        uqa_operators::fit_pool_calibration(&distances, RelevantSampleSplit::default(), 0.5)
            .map_err(|error| {
                SQLError::Internal(format!("calibrate hierarchy vector pool: {error}"))
            })?;
    let mut distance = distances.into_iter();
    for retrieval in physical {
        for entry in &mut retrieval.entries {
            let value = distance.next().ok_or_else(|| {
                SQLError::Internal("hierarchy vector calibration lost a candidate".into())
            })?;
            entry.score = transform
                .as_ref()
                .map_or(Ok(0.5), |transform| {
                    transform.calibrate_one(value).map_err(|error| {
                        SQLError::Internal(format!("calibrate hierarchy vector candidate: {error}"))
                    })
                })?
                .clamp(1e-6, 1.0 - 1e-6);
        }
        retrieval
            .entries
            .retain(|entry| threshold.is_none_or(|minimum| entry.score >= minimum));
    }
    if distance.next().is_some() {
        return Err(SQLError::Internal(
            "hierarchy vector calibration left an unmatched candidate".into(),
        ));
    }
    Ok(())
}
