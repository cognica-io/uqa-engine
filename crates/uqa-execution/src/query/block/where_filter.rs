//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Mixed SQL WHERE evaluation for boolean filters and row-emitting search functions.

use super::context::{observes_score, RetrievalOutput};
use super::{CTEScope, SQLError, SQLParam, ScalarExpr, ScoredEntry, SingleRelation, SourceContext};
use std::collections::{BTreeMap, BTreeSet};
use uqa_core::DocId;

mod scalar;

struct DocumentFilterInput {
    schema: crate::RowSchema,
    document_id: uqa_sql::ast::InternalColumnRef,
    doc_ids: Vec<DocId>,
    documents: Vec<uqa_storage::document_store::Document>,
}

fn filter_documents<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    input: DocumentFilterInput,
    filter: &ScalarExpr,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<Vec<ScoredEntry>, SQLError> {
    let DocumentFilterInput {
        schema,
        document_id,
        doc_ids,
        documents,
    } = input;
    // The caller's scope must be used rather than a fresh one: it carries the
    // CTE rows and the scalar-subquery plans this predicate may reference. A
    // fresh scope leaves those slots empty, so a residual predicate combining
    // a retrieval function with `IN (SELECT ...)`, `EXISTS`, or a scalar
    // subquery would fail to resolve slot 0.
    if documents.len() != doc_ids.len() {
        return Err(SQLError::Internal(
            "physical table filter document/id width mismatch".into(),
        ));
    }
    let rows = documents
        .into_iter()
        .zip(doc_ids)
        .map(|(document, doc_id)| {
            let mut values = schema
                .columns()
                .iter()
                .map(|column| {
                    document
                        .get(column)
                        .cloned()
                        .unwrap_or(uqa_core::Value::Null)
                })
                .collect::<Vec<_>>();
            values.push(uqa_sql::semantics::doc_id_value(doc_id)?);
            Ok(crate::PhysicalRow::from_values(values))
        })
        .collect::<Result<Vec<_>, SQLError>>()?;
    let rows = crate::query::relational::output::execute_filter_physical_rows(
        context.relational,
        schema,
        rows,
        filter.clone(),
        params,
        ctes,
    )?;
    rows.into_iter()
        .map(|row| {
            match row
                .schema
                .internal_slot(document_id)
                .and_then(|slot| row.physical_value_at(slot))
            {
                Some(uqa_core::Value::Int(doc_id)) if *doc_id >= 0 => Ok(ScoredEntry {
                    doc_id: *doc_id as DocId,
                    score: 0.0,
                }),
                _ => Err(SQLError::Internal(
                    "physical table filter lost its document id".into(),
                )),
            }
        })
        .collect()
}

fn filter_table_rows<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
    qualifier: &str,
    filter: &ScalarExpr,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<Vec<ScoredEntry>, SQLError> {
    let definitions = context
        .documents
        .column_definitions(table)
        .map_err(|error| SQLError::Internal(format!("read table schema for `{table}`: {error}")))?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    let candidates = crate::query::key_candidates::key_candidates(
        filter,
        params,
        crate::query::key_candidates::IdentityColumns::new(&definitions, false, |name| name),
    );
    // When the predicate reads a known column set, evaluate it against
    // a per-row field projection fetched in one storage scan instead
    // of materialising every document. `_doc_id` names the row's identity, which the filter schema carries, unless the table stores a column of that name.
    let mut columns = std::collections::BTreeSet::new();
    let collected_columns = filter.collect_columns(&mut columns);
    let references_tableoid = columns.contains(uqa_sql::semantics::TABLE_OID_COLUMN);
    if candidates.is_none() && collected_columns && !references_tableoid {
        let doc_ids = context.documents.document_ids(table)?;
        let names: Vec<String> = columns
            .into_iter()
            .filter(|name| {
                name != uqa_sql::semantics::DOC_ID_COLUMN
                    || definitions
                        .iter()
                        .any(|definition| definition.name == *name)
            })
            .collect();
        let documents = if names.is_empty() {
            // A constant predicate needs only the candidate document ids. Some persistent stores represent a zero-column projection as an empty result map, so asking storage for no fields incorrectly makes every listed row look missing.
            vec![uqa_storage::document_store::Document::new(); doc_ids.len()]
        } else {
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let field_values = context.documents.document_fields(table, &doc_ids, &refs)?;
            let mut documents = Vec::with_capacity(doc_ids.len());
            for &doc_id in &doc_ids {
                let values = field_values.get(&doc_id).ok_or_else(|| {
                    SQLError::Internal(format!(
                        "WHERE scan: document {doc_id} listed by table `{table}` disappeared during the statement"
                    ))
                })?;
                let mut document = uqa_storage::document_store::Document::new();
                for (name, value) in names.iter().zip(values) {
                    document.insert(name.clone(), value.clone());
                }
                documents.push(document);
            }
            documents
        };
        let (schema, document_id) = table_filter_schema(context, table, qualifier, names)?;
        return filter_documents(
            context,
            DocumentFilterInput {
                schema,
                document_id,
                doc_ids,
                documents,
            },
            filter,
            params,
            ctes,
        );
    }
    let (doc_ids, mut documents) = whole_rows(context, table, candidates)?;
    if references_tableoid && !documents.is_empty() {
        let oid = uqa_core::Value::Int(crate::catalog::projection::table_relation_oid(
            &context.catalog,
            table,
        )?);
        for document in &mut documents {
            document.insert(uqa_sql::semantics::TABLE_OID_COLUMN.into(), oid.clone());
        }
    }
    let mut columns = context.text_indexes.column_names(table).map_err(|error| {
        SQLError::Internal(format!("read table columns for `{table}`: {error}"))
    })?;
    if references_tableoid
        && !columns
            .iter()
            .any(|column| column == uqa_sql::semantics::TABLE_OID_COLUMN)
    {
        columns.push(uqa_sql::semantics::TABLE_OID_COLUMN.into());
    }
    let (schema, document_id) = table_filter_schema(context, table, qualifier, columns)?;
    filter_documents(
        context,
        DocumentFilterInput {
            schema,
            document_id,
            doc_ids,
            documents,
        },
        filter,
        params,
        ctes,
    )
}

/// The whole rows a filter is evaluated on: each row at an identity `candidates` names that exists, read once, or every row of the table.
fn whole_rows<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
    candidates: Option<Vec<DocId>>,
) -> Result<(Vec<DocId>, Vec<uqa_storage::document_store::Document>), SQLError> {
    let Some(candidates) = candidates else {
        let doc_ids = context.documents.document_ids(table)?;
        let mut documents = Vec::with_capacity(doc_ids.len());
        for &doc_id in &doc_ids {
            documents.push(context.documents.document(table, doc_id)?.ok_or_else(|| {
                SQLError::Internal(format!(
                    "WHERE scan: document {doc_id} listed by table `{table}` disappeared during the statement"
                ))
            })?);
        }
        return Ok((doc_ids, documents));
    };
    let mut doc_ids = Vec::with_capacity(candidates.len());
    let mut documents = Vec::with_capacity(candidates.len());
    for doc_id in candidates {
        if let Some(document) = context.documents.document(table, doc_id)? {
            doc_ids.push(doc_id);
            documents.push(document);
        }
    }
    Ok((doc_ids, documents))
}

fn table_filter_columns<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
    qualifier: &str,
    columns: Vec<String>,
) -> Result<(crate::RowSchema, Vec<uqa_sql::ast::ColumnDef>), SQLError> {
    let definitions = context
        .documents
        .column_definitions(table)
        .map_err(|error| SQLError::Internal(format!("read table schema for `{table}`: {error}")))?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    let types = columns
        .iter()
        .map(|column| {
            if column == uqa_sql::semantics::TABLE_OID_COLUMN {
                return Some(uqa_sql::ast::ColumnType::Oid);
            }
            definitions
                .iter()
                .find(|definition| definition.name == *column)
                .map(|definition| definition.ty.clone())
        })
        .collect::<Vec<_>>();
    let identities = columns
        .iter()
        .map(|column| crate::ColumnIdentity::qualified(qualifier, column))
        .collect::<Vec<_>>();
    let schema = crate::RowSchema::with_identities(columns, identities, types);
    Ok((schema, definitions))
}

fn table_filter_schema<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
    qualifier: &str,
    columns: Vec<String>,
) -> Result<(crate::RowSchema, uqa_sql::ast::InternalColumnRef), SQLError> {
    let (schema, definitions) = table_filter_columns(context, table, qualifier, columns)?;
    let document_id = uqa_sql::ast::InternalRelationId::allocate().column(0);
    let schema = crate::RowSchema::append_internal_typed(
        &schema,
        &[(document_id, Some(uqa_sql::ast::ColumnType::BigInteger))],
    );
    // The row's identity answers `_meta.doc_id`, and `_doc_id` unless the table stores a column of that name.
    let slot = schema
        .internal_slot(document_id)
        .ok_or_else(|| SQLError::Internal("filter document identity has no slot".into()))?;
    let ty = Some(uqa_sql::ast::ColumnType::BigInteger);
    let mut aliases = vec![(
        crate::ColumnIdentity::qualified(
            uqa_sql::semantics::META_QUALIFIER,
            uqa_sql::semantics::META_DOC_ID_COLUMN,
        ),
        slot,
        ty.clone(),
    )];
    if !definitions
        .iter()
        .any(|definition| definition.name == uqa_sql::semantics::DOC_ID_COLUMN)
    {
        aliases.push((
            crate::ColumnIdentity::qualified(qualifier, uqa_sql::semantics::DOC_ID_COLUMN),
            slot,
            ty.clone(),
        ));
        aliases.push((
            crate::ColumnIdentity::unqualified(uqa_sql::semantics::DOC_ID_COLUMN),
            slot,
            ty,
        ));
    }
    let schema = crate::RowSchema::with_physical_identity_aliases(&schema, &aliases);
    Ok((schema, document_id))
}

pub(super) fn execute_mixed_where<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    relation: SingleRelation<'_>,
    filter: &ScalarExpr,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    output: RetrievalOutput,
) -> Result<Vec<ScoredEntry>, SQLError> {
    let filter = bind_table_filter(
        context,
        relation.relation_name,
        relation.qualifier,
        filter,
        params,
        ctes,
    )?;
    execute_bound_mixed_where(context, relation, &filter, params, ctes, output)
}

/// Execute a relation-local retrieval predicate with the same declared SQL operand coercions as ordinary row filters. Its columns have already been bound to this physical relation by source construction.
pub fn execute_typed_retrieval<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
    filter: Option<&ScalarExpr>,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<Option<Vec<ScoredEntry>>, SQLError> {
    typed_retrieval_input(
        context,
        table,
        filter,
        params,
        ctes,
        false,
        RetrievalOutput::CompleteScores,
    )?
    .map(|entries| match entries {
        crate::query::scored_input::ProducedScoredEntries::Materialized(entries) => Ok(entries),
        crate::query::scored_input::ProducedScoredEntries::Captured(entries, mut statistics) => {
            statistics.begin();
            let rows = entries.collect::<Result<Vec<_>, _>>()?;
            statistics.index_only(rows.len());
            Ok(rows)
        }
    })
    .transpose()
}

/// Capture eligible complete text scores through the same SQL coercion, optimizer and fallback boundaries as ordinary relation-local retrieval.
pub fn capture_typed_retrieval<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
    filter: Option<&ScalarExpr>,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    output: RetrievalOutput,
) -> Result<Option<crate::query::scored_input::ProducedScoredEntries>, SQLError> {
    typed_retrieval_input(context, table, filter, params, ctes, true, output)
}

fn typed_retrieval_input<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
    filter: Option<&ScalarExpr>,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    capture: bool,
    output: RetrievalOutput,
) -> Result<Option<crate::query::scored_input::ProducedScoredEntries>, SQLError> {
    let Some(filter) = filter else {
        return Ok(None);
    };
    let mut filter = filter.clone();
    // Retrieval IR already uses physical field names. Preserve that relation-local binding for the scalar portion too, including aliases over inherited tables.
    uqa_sql::plan::rewrite_scalar_expression(&mut filter, &mut |expression| {
        if let ScalarExpr::QualifiedColumn { column, .. } = expression {
            *expression = ScalarExpr::Column(std::mem::take(column));
        }
    });
    let filter = bind_table_filter(context, table, table, &filter, params, ctes)?;
    let rows = if capture {
        context
            .relation_retrieval
            .captured(table, Some(&filter), params, output)?
    } else {
        context
            .relation_retrieval
            .optimized(table, Some(&filter), params, output)?
            .map(Into::into)
    };
    if let Some(rows) = rows {
        return Ok(Some(rows));
    }
    if !uqa_sql::semantics::contains_retrieval(&filter) {
        return Ok(None);
    }
    execute_bound_mixed_where(
        context,
        SingleRelation {
            relation_name: table,
            reference_name: table,
            qualifier: table,
        },
        &filter,
        params,
        ctes,
        output,
    )
    .map(|rows| Some(rows.into()))
}

fn execute_bound_mixed_where<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    relation: SingleRelation<'_>,
    filter: &ScalarExpr,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    output: RetrievalOutput,
) -> Result<Vec<ScoredEntry>, SQLError> {
    let mut rows = execute_mixed_where_expr(context, relation, filter, params, ctes, output)?;
    rows.sort_by_key(|e| e.doc_id);
    Ok(rows)
}

/// Deliver matching identities to the command's retained candidate owner. Scalar predicates use the local table cursor and a residual filter, retaining indexed probes; retrieval expressions keep their scored carrier semantics.
pub fn visit_where_doc_ids<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
    qualifier: &str,
    filter: &ScalarExpr,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    visitor: &mut dyn FnMut(DocId) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let filter = bind_table_filter(context, table, qualifier, filter, params, ctes)?;
    let filter = &filter;
    if !uqa_sql::semantics::contains_retrieval(filter) {
        return scalar::visit(context, table, qualifier, filter, params, ctes, visitor);
    }
    let relation = SingleRelation {
        relation_name: table,
        reference_name: table,
        qualifier,
    };
    let output = if observes_score(filter, ctes.scalar_subqueries(), false) {
        RetrievalOutput::CompleteScores
    } else {
        RetrievalOutput::Membership
    };
    let references_tableoid = expression_references_tableoid(filter);
    let optimized = if references_tableoid {
        None
    } else {
        context
            .relation_retrieval
            .optimized(table, Some(filter), params, output)?
    };
    let scored = if is_jsonpath_fts_match_filter(filter) {
        execute_mixed_where_expr(context, relation, filter, params, ctes, output)?
    } else if let Some(entries) = optimized {
        entries
    } else {
        match filter {
            ScalarExpr::Func { name, args, .. } if uqa_sql::registry::is_registered(name) => {
                context
                    .relation_retrieval
                    .function(table, table, name, args, params, output)?
            }
            other => execute_mixed_where_expr(context, relation, other, params, ctes, output)?,
        }
    };
    for entry in scored {
        context.scans.runtime.check_cancelled()?;
        visitor(entry.doc_id)?;
    }
    Ok(())
}

fn bind_table_filter<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
    qualifier: &str,
    filter: &ScalarExpr,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<ScalarExpr, SQLError> {
    let columns = context
        .documents
        .column_definitions(table)
        .map_err(|error| {
            SQLError::Internal(format!("read comparison schema for `{table}`: {error}"))
        })?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    let schema = crate::RowSchema::with_qualified_types(
        qualifier,
        columns.iter().map(|column| column.name.clone()).collect(),
        columns
            .iter()
            .map(|column| Some(column.ty.clone()))
            .collect(),
    );
    Ok(context
        .relational
        .evaluator(params, ctes)?
        .bind_type_introspection(filter.clone(), &schema))
}

fn expression_references_tableoid(expression: &ScalarExpr) -> bool {
    let mut columns = BTreeSet::new();
    expression.collect_columns(&mut columns)
        && columns.contains(uqa_sql::semantics::TABLE_OID_COLUMN)
}

fn is_jsonpath_fts_match_filter(filter: &ScalarExpr) -> bool {
    match filter {
        ScalarExpr::Func { name, args, .. } => is_jsonpath_fts_match(name, args),
        _ => false,
    }
}

fn execute_mixed_where_expr<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    relation: SingleRelation<'_>,
    filter: &ScalarExpr,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    output: RetrievalOutput,
) -> Result<Vec<ScoredEntry>, SQLError> {
    let SingleRelation {
        relation_name: table,
        reference_name: signal_table,
        qualifier,
    } = relation;
    match filter {
        ScalarExpr::And(parts) => {
            let mut iter = parts.iter();
            let Some(first) = iter.next() else {
                return all_table_rows(context, table);
            };
            let mut out = execute_mixed_where_expr(context, relation, first, params, ctes, output)?;
            for part in iter {
                let rhs = execute_mixed_where_expr(context, relation, part, params, ctes, output)?;
                out = intersect_scored(out, rhs);
            }
            Ok(out)
        }
        ScalarExpr::Or(parts) => {
            let mut out = Vec::new();
            for part in parts {
                out = union_scored(
                    out,
                    execute_mixed_where_expr(context, relation, part, params, ctes, output)?,
                );
            }
            Ok(out)
        }
        // NOT is only a set complement when the inner predicate cannot
        // evaluate to NULL for any row (search functions produce
        // definite match sets). Column predicates go through the
        // row evaluator so `NOT (col = 5)` keeps SQL three-valued
        // semantics: rows where `col` is NULL match neither side.
        ScalarExpr::Not(inner) if expr_is_null_free(inner) => complement_scored(
            context,
            table,
            execute_mixed_where_expr(context, relation, inner, params, ctes, output)?,
        ),
        ScalarExpr::Func { name, args, .. } if uqa_sql::registry::is_registered(name) => {
            if is_jsonpath_fts_match(name, args) {
                filter_table_rows(context, table, qualifier, filter, params, ctes)
            } else {
                context
                    .relation_retrieval
                    .function(table, signal_table, name, args, params, output)
            }
        }
        other => filter_table_rows(context, table, qualifier, other, params, ctes),
    }
}

fn is_jsonpath_fts_match(name: &str, args: &[ScalarExpr]) -> bool {
    name.eq_ignore_ascii_case("fts_match")
        && matches!(
            args.get(1),
            Some(ScalarExpr::Literal(uqa_core::Value::Str(path))) if path.trim_start().starts_with('$')
        )
}

pub use uqa_sql::semantics::expr_is_null_free;

fn all_table_rows<S: Clone + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
) -> Result<Vec<ScoredEntry>, SQLError> {
    Ok(context
        .documents
        .document_ids(table)?
        .into_iter()
        .map(|doc_id| ScoredEntry { doc_id, score: 0.0 })
        .collect())
}

fn intersect_scored(left: Vec<ScoredEntry>, right: Vec<ScoredEntry>) -> Vec<ScoredEntry> {
    let right_scores: BTreeMap<DocId, f64> =
        right.into_iter().map(|e| (e.doc_id, e.score)).collect();
    let mut out = Vec::new();
    for entry in left {
        if let Some(rhs) = right_scores.get(&entry.doc_id) {
            out.push(ScoredEntry {
                doc_id: entry.doc_id,
                score: entry.score + rhs,
            });
        }
    }
    out
}

fn union_scored(left: Vec<ScoredEntry>, right: Vec<ScoredEntry>) -> Vec<ScoredEntry> {
    let mut scores: BTreeMap<DocId, f64> = BTreeMap::new();
    for entry in left.into_iter().chain(right) {
        *scores.entry(entry.doc_id).or_insert(0.0) += entry.score;
    }
    scores
        .into_iter()
        .map(|(doc_id, score)| ScoredEntry { doc_id, score })
        .collect()
}

fn complement_scored<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    table: &str,
    rows: Vec<ScoredEntry>,
) -> Result<Vec<ScoredEntry>, SQLError> {
    let excluded: BTreeSet<DocId> = rows.into_iter().map(|e| e.doc_id).collect();
    Ok(context
        .documents
        .document_ids(table)?
        .into_iter()
        .filter(|doc_id| !excluded.contains(doc_id))
        .map(|doc_id| ScoredEntry { doc_id, score: 0.0 })
        .collect())
}
