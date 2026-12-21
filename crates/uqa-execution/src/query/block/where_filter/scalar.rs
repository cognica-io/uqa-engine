//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar mutation qualification retains one projected row and bounded visible-identity pages.

use super::{CTEScope, DocId, SQLError, SQLParam, ScalarExpr, SourceContext};
use crate::physical::physical_exec_error;
use crate::{Filter, PhysicalOperator, PhysicalRowIteratorScan};
use std::collections::BTreeSet;

mod rows;

#[cfg(test)]
mod tests;

pub(super) fn visit<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
    qualifier: &str,
    filter: &ScalarExpr,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    visitor: &mut dyn FnMut(DocId) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let source = context.scans.tables.table(table)?;
    let definitions = source.column_definitions();
    let mut requested = BTreeSet::new();
    let projected = filter.collect_columns(&mut requested);
    let tableoid = requested.contains(uqa_sql::semantics::TABLE_OID_COLUMN);
    let stored_id = definitions
        .iter()
        .any(|column| column.name == uqa_sql::semantics::DOC_ID_COLUMN);
    let metadata = reads_document_identity(filter, stored_id);
    let columns = if projected {
        requested
            .into_iter()
            .filter(|name| {
                name != uqa_sql::semantics::TABLE_OID_COLUMN
                    && (name != uqa_sql::semantics::DOC_ID_COLUMN || stored_id)
            })
            .collect::<Vec<_>>()
    } else {
        context.text_indexes.column_names(table).map_err(|error| {
            SQLError::Internal(format!("read table columns for `{table}`: {error}"))
        })?
    };
    let mut names = columns.clone();
    let table_oid = tableoid
        .then(|| crate::catalog::projection::table_relation_oid(&context.catalog, table))
        .transpose()?
        .map(uqa_core::Value::Int);
    if tableoid {
        names.push(uqa_sql::semantics::TABLE_OID_COLUMN.into());
    }
    let schema = if metadata {
        super::table_filter_schema(context, table, qualifier, names)?.0
    } else {
        super::table_filter_columns(context, table, qualifier, names)?.0
    };
    let bytes = context.scans.runtime.work_mem_bytes()?;
    let cancellation = context.scans.runtime.cancellation;
    let changes = if ctes.reads_command_overlay() {
        context
            .scans
            .tables
            .command_overlay_changes(table)?
            .unwrap_or_default()
    } else {
        crate::query::document_changes::DocumentChanges::default()
    };
    let ordered = |ids: crate::query::SelectedIds| {
        ids.into_heap_order(source.as_ref(), Some(&changes), bytes)
    };
    let candidates = if let Some((keys, access)) = crate::query::key_candidates::key_selection(
        filter,
        params,
        crate::query::key_candidates::IdentityColumns::new(
            &definitions,
            source.maps_integer_keys(),
            |name| name,
        ),
    ) {
        let keys =
            crate::query::SelectedIds::from_sorted(keys, bytes, cancellation)?.with_source(access);
        Some(rows::Candidates::Keys(ordered(keys)?.cursor()))
    } else {
        crate::query::index_candidates::IndexCandidates {
            reads: context.scans.tables,
            table,
            columns: &definitions,
            visible: &str::to_owned,
            params,
            command_visible: ctes.reads_command_overlay(),
            cancellation,
            bytes,
        }
        .select(filter)?
        .map(ordered)
        .transpose()?
        .map(|ids| rows::Candidates::Index(ids.cursor()))
    };
    let rows = rows::ScalarRows::new(
        context, table, qualifier, source, &columns, projected, metadata, table_oid, candidates,
        changes,
    )?;
    // Preserve WHERE's point-projection read contract. A general borrowed scan may populate a database-wide decoded cache, which is a separate owner from this command's candidate work.
    let scan = PhysicalRowIteratorScan::new(schema, Box::new(rows))
        .with_batch_size(std::num::NonZeroUsize::MIN);
    let (scan, evaluator) =
        crate::physical::construction::OperatorBuild::run(Box::new(scan), |_| {
            context.relational.evaluator(params, ctes)
        })?;
    let mut filtered = Filter::with_evaluator(scan, filter.clone(), evaluator);
    visit_filtered(&mut filtered, visitor)
}

fn reads_document_identity(filter: &ScalarExpr, stored_id: bool) -> bool {
    let mut metadata = false;
    filter.visit(&mut |expression| match expression {
        ScalarExpr::QualifiedColumn { qualifier, column }
            if qualifier == uqa_sql::semantics::META_QUALIFIER
                && column == uqa_sql::semantics::META_DOC_ID_COLUMN =>
        {
            metadata = true;
        }
        ScalarExpr::Column(column) | ScalarExpr::QualifiedColumn { column, .. }
            if !stored_id && column == uqa_sql::semantics::DOC_ID_COLUMN =>
        {
            metadata = true;
        }
        _ => {}
    });
    metadata
}

fn visit_filtered(
    operator: &mut dyn PhysicalOperator,
    visitor: &mut dyn FnMut(DocId) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    operator.open().map_err(physical_exec_error)?;
    let result = (|| {
        while let Some(batch) = operator.next().map_err(physical_exec_error)? {
            for row in batch.rows {
                match row.tuple_origins() {
                    [crate::RowLockTupleOrigin {
                        tuple: crate::RowLockTuple::Document(doc_id),
                        ..
                    }] => visitor(*doc_id)?,
                    _ => {
                        return Err(SQLError::Internal(
                            "physical table filter lost its document identity".into(),
                        ))
                    }
                }
            }
        }
        Ok(())
    })();
    let closed = operator.close().map_err(physical_exec_error);
    result.and(closed)
}
