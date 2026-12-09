//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Execute VACUUM target locking, physical rewrites, compaction and statistics refresh.
use analyze::SelectedAnalyzeTarget;
use uqa_sql::{
    ast::{VacuumStmt, VacuumTarget},
    maintenance::{IndexCleanup, MaintenanceCommand, MaintenanceRequest},
    SQLError, SQLResult,
};
use uqa_storage::StorageBackendError;
pub mod analyze;
mod context;
pub mod diskann;
pub mod heap;
pub mod scan;
#[cfg(test)]
mod tests;
pub use context::*;

struct MaintenanceTarget<'a> {
    relation: SelectedAnalyzeTarget,
    columns: &'a [String],
}

fn select_targets<'a>(
    context: &VacuumContext<'_>,
    requested: &'a [VacuumTarget],
    operation: MaintenanceRequest,
) -> Result<Vec<MaintenanceTarget<'a>>, SQLError> {
    if requested.is_empty() {
        return Ok(context
            .maintenance
            .select_targets(None, false, operation)?
            .into_iter()
            .map(|relation| MaintenanceTarget {
                relation,
                columns: &[],
            })
            .collect());
    }
    let mut selected = Vec::new();
    for request in requested {
        let relations = context.maintenance.select_targets(
            Some(request.local_relation_name()?),
            request.include_descendants,
            operation,
        )?;
        selected.extend(relations.into_iter().map(|relation| MaintenanceTarget {
            relation,
            columns: &request.columns,
        }));
    }
    Ok(selected)
}

fn analyze_relations(
    context: &VacuumContext<'_>,
    targets: Vec<MaintenanceTarget<'_>>,
    operation: MaintenanceRequest,
) -> Result<(), SQLError> {
    for target in targets {
        context
            .maintenance
            .analyze_target(target.relation, target.columns, operation)
            .map_err(|error| uqa_sql::catalog::errors::storage_error("ANALYZE", &error))?;
    }
    Ok(())
}

pub fn run_analyze(
    context: &VacuumContext<'_>,
    requested: &[VacuumTarget],
) -> Result<SQLResult, SQLError> {
    run_analyze_with_options(context, requested, false)
}

pub fn run_analyze_with_options(
    context: &VacuumContext<'_>,
    requested: &[VacuumTarget],
    skip_locked: bool,
) -> Result<SQLResult, SQLError> {
    let operation = MaintenanceCommand::Analyze.with_skip_locked(skip_locked);
    let targets = select_targets(context, requested, operation)?;
    analyze_relations(context, targets, operation)?;
    Ok(SQLResult::empty())
}

fn vacuum_storage_error(context: &str, error: impl std::fmt::Display) -> StorageBackendError {
    StorageBackendError::Other(format!("{context}: {error}"))
}

pub fn rewrite_full_vacuum_table(
    context: &VacuumContext<'_>,
    table_name: &str,
) -> Result<(), StorageBackendError> {
    let table = context
        .relations
        .require_table(table_name)
        .map_err(|error| vacuum_storage_error("resolve VACUUM FULL relation", error))?;
    let stats = table.statistics();
    let documents = {
        let store = table.documents();
        let mut ids = store.doc_ids()?;
        ids.sort_unstable();
        let documents = store.get_stored_many(&ids)?;
        let mut rows = Vec::with_capacity(ids.len());
        for doc_id in ids {
            let document = documents.get(&doc_id).cloned().ok_or_else(|| {
                StorageBackendError::Other(format!(
                    "VACUUM FULL relation `{table_name}` listed document {doc_id} but did not return it"
                ))
            })?;
            let vectors = table
                .document_vectors(document.fields())
                .map_err(|error| vacuum_storage_error("snapshot VACUUM FULL vectors", error))?;
            rows.push((doc_id, document, vectors));
        }
        rows
    };
    table.clear_documents()?;
    table.clear_text_index()?;
    for index in table.vector_indexes().live_mut()?.values_mut() {
        index.clear()?;
    }
    context.storage.clear_btree_indexes(table_name)?;
    table.clear_value_indexes()?;
    for (doc_id, document, vectors) in documents {
        context
            .rows
            .restore_document(table_name, doc_id, document, vectors)
            .map_err(|error| vacuum_storage_error("rewrite VACUUM FULL row", error))?;
    }
    context
        .rows
        .refresh_indexes(table_name)
        .map_err(|error| vacuum_storage_error("rebuild VACUUM FULL indexes", error))?;
    stats.restore();
    if stats.loaded()
        && !stats.dirty()
        && table.persistence() != uqa_sql::ast::RelationPersistence::Temporary
    {
        stats.persist(table_name)?;
    }
    table.mark_doc_count_dirty();
    context.rows.note_table_data_changed();
    Ok(())
}

pub fn run_vacuum(
    context: &VacuumContext<'_>,
    statement: &VacuumStmt,
) -> Result<SQLResult, SQLError> {
    let execution = uqa_sql::maintenance::analyze_vacuum(statement)?;
    if context.transactions.depth() != 0 {
        return Err(SQLError::Routine {
            sqlstate: "25001".into(),
            message: "VACUUM cannot run inside a transaction block".into(),
        });
    }

    if execution.only_database_stats() {
        return Ok(SQLResult::empty());
    }
    let selected = select_targets(context, &statement.targets, execution.request())?;
    let empty_database = selected.is_empty() && statement.targets.is_empty();
    let selected_count = selected.len();
    let mut vacuumed = Vec::with_capacity(selected.len());
    for target in selected {
        if context
            .maintenance
            .vacuum_target(&target.relation, &execution)
            .map_err(|error| crate::storage_errors::storage_error("VACUUM", &error))?
        {
            vacuumed.push(target);
        }
    }
    if vacuumed.is_empty() && !empty_database {
        return Ok(SQLResult::empty());
    }
    if execution.full() {
        context.storage.vacuum()
    } else if execution.index_cleanup == IndexCleanup::Off {
        Ok(())
    } else {
        let scope = if statement.targets.is_empty() && vacuumed.len() == selected_count {
            uqa_storage::StorageReclamation::Database
        } else {
            uqa_storage::StorageReclamation::IndexMaintenance
        };
        context.storage.finish_reclamation(scope)
    }
    .map_err(|error| crate::storage_errors::storage_error("VACUUM", &error))?;
    if execution.analyze() {
        analyze_relations(context, vacuumed, execution.request())?;
    }
    Ok(SQLResult::empty())
}
