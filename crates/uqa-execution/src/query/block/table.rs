//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Single-table access-path execution.

mod ordered;
use crate::operator_tree::query::AcceleratedAccess;
use ordered::OrderedRead;

use super::context::RetrievalOutput;
use crate::query::scored_input::DeferredOrder;
use uqa_sql::schema::ScalarTypeSchema;

use super::{
    build_facet_output, combine_filter_parts, execute_mixed_where,
    execute_query_block_operator_output, expand_from_star_columns, facet_projection_fields,
    flatten_and_filter_parts, post_retrieval_score_top_k, projection_columns,
    score_limited_text_filter, score_order_top_k, AccessPathPlan, BoundSingleRelation, CTEScope,
    FacetExecution, QueryBlockPlan, QueryOutput, QueryOutputMode, SQLError, SQLParam, ScalarExpr,
    ScoredDocumentSource, ScoredInput, SingleRelation, SourceContext, SourceProjection,
    TABLE_OID_COLUMN,
};

pub(super) enum TableAccess<'a> {
    Ordered(OrderedRead<'a>),
    Accelerated(AcceleratedAccess),
}

/// SELECT and EXPLAIN must agree on which predicates actually drive the scan.
/// A later ordered key has no leading-key restriction in a column posting list.
pub(super) fn select_access<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    stmt: &QueryBlockPlan,
    bound: BoundSingleRelation<'a>,
    definition: &crate::catalog::CatalogTableSnapshot,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    input: Option<(&ScalarExpr, RetrievalOutput)>,
) -> Result<Option<TableAccess<'a>>, SQLError> {
    let ordered = || ordered::ordered_read(context, stmt, bound, definition, params, ctes);
    let Some((filter, output)) = input else {
        return Ok(ordered()?.map(TableAccess::Ordered));
    };
    let accelerate = || {
        context.relation_retrieval.plan_accelerated(
            bound.relation.relation_name,
            Some(filter),
            params,
            output,
        )
    };
    if matches!(filter, ScalarExpr::And(_)) {
        let candidate = accelerate()?;
        if !matches!(candidate, Some(AcceleratedAccess::Equality(_))) {
            if let Some(range) = ordered()? {
                return Ok(Some(TableAccess::Ordered(range)));
            }
        }
        return Ok(candidate.map(TableAccess::Accelerated));
    }
    if let Some(range) = ordered()? {
        return Ok(Some(TableAccess::Ordered(range)));
    }
    Ok(accelerate()?.map(TableAccess::Accelerated))
}

pub(super) fn retrieval_output(
    block: &QueryBlockPlan,
    stored_score: bool,
    mode: &QueryOutputMode<'_>,
) -> RetrievalOutput {
    if (mode.retains_unprojected_scores()
        && !matches!(block.compute, uqa_sql::plan::ComputePlan::Aggregate))
        || uqa_sql::binding::scoped_references::query_inputs(block)
            .any(|e| super::context::observes_score(e, &block.subqueries, stored_score))
    {
        RetrievalOutput::CompleteScores
    } else {
        RetrievalOutput::Membership
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "preserves SELECT schema and row identity"
)]
pub fn run_single_table_select_output<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    bound_relation: BoundSingleRelation<'_>,
    block: &'a QueryBlockPlan,
    stmt: &'a QueryBlockPlan,
    params: &'a [SQLParam],
    ctes: &'a CTEScope<S>,
    output_mode: QueryOutputMode<'a>,
) -> Result<QueryOutput, SQLError> {
    let BoundSingleRelation { relation, schema } = bound_relation;
    let SingleRelation {
        reference_name,
        relation_name: table,
        qualifier,
    } = relation;
    let catalog = ctes.catalog_read_view()?;
    let resolution = ctes.relation_name_resolution()?;
    let table_snapshot = catalog
        .table_resolved(&resolution, table)?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    let open_document = table_snapshot.columns.is_empty() && !table_snapshot.columns_declared;
    let has_stored_score_column = table_snapshot
        .columns
        .iter()
        .any(|column| column.name == super::SCORE_COLUMN);
    let predicate = stmt
        .r#where
        .as_ref()
        .map(|predicate| {
            Ok::<_, SQLError>(
                context
                    .relational
                    .evaluator(params, ctes)?
                    .bind_type_introspection(predicate.clone(), schema),
            )
        })
        .transpose()?;
    let score_top_k = if !has_stored_score_column
        && matches!(
            block.access,
            AccessPathPlan::OperatorTree {
                score_limit_pushdown: true
            }
        ) {
        score_order_top_k(stmt, context, params, ctes)?
            .filter(|_| score_limited_text_filter(stmt.r#where.as_ref()))
    } else {
        None
    };
    let post_retrieval_top_k = if has_stored_score_column {
        None
    } else {
        post_retrieval_score_top_k(stmt, context, params, ctes)?
    };
    // Try the operator-tree pipeline first: lower the WHERE clause to
    // an `OperatorTree`, run `QueryOptimizer` (10 algebraic / graph-
    // aware / fusion-reordering passes - compatibility), then execute
    // through `PlanExecutor` against an `EngineDriver`. The bridge
    // returns `None` for shapes that are not posting-list access paths
    // (arithmetic across columns, subqueries, window calls, ...); those
    // remain scalar predicates in this relational filter node.
    let retrieval = context.relation_retrieval;
    let score_bearing_filter = stmt
        .r#where
        .as_ref()
        .is_some_and(uqa_sql::semantics::contains_retrieval);
    let output = if score_bearing_filter {
        post_retrieval_top_k.map_or_else(
            || retrieval_output(stmt, has_stored_score_column, &output_mode),
            RetrievalOutput::RankedScores,
        )
    } else if matches!(block.access, AccessPathPlan::Bitmap) {
        RetrievalOutput::Bitmap
    } else {
        RetrievalOutput::CompleteScores
    };
    let input = predicate
        .as_ref()
        .filter(|_| block.access.uses_operator_tree() && score_top_k.is_none())
        .map(|filter| (filter, output));
    let (ordered, accelerated) = match select_access(
        context,
        stmt,
        bound_relation,
        table_snapshot,
        params,
        ctes,
        input,
    )? {
        Some(TableAccess::Ordered(read)) => (Some(read), None),
        Some(TableAccess::Accelerated(tree)) => (None, Some(tree)),
        None => (None, None),
    };
    let mut traversal = IndexTraversal::Membership;
    let mut equality = None;
    let optimised: Option<crate::query::scored_input::ScoredEntriesProducer<'_>> = if ordered
        .is_some()
        || !block.access.uses_operator_tree()
    {
        None
    } else if let (Some(top_k), Some(ScalarExpr::Func { name, args, .. })) =
        (score_top_k, stmt.r#where.as_ref())
    {
        Some(Box::new(move || {
            retrieval
                .function(
                    table,
                    reference_name,
                    name,
                    args,
                    params,
                    RetrievalOutput::RankedScores(top_k),
                )
                .map(Into::into)
        }))
    } else if let Some(tree) = accelerated {
        match tree {
            AcceleratedAccess::Equality(probe) => {
                traversal = IndexTraversal::Point;
                equality = Some(probe);
                None
            }
            AcceleratedAccess::Tree(tree) => {
                if let Some(access) = DirectIndex::selected(&tree) {
                    traversal =
                        access.traversal(context, stmt, params, ctes, schema, table_snapshot)?;
                }
                Some(retrieval.accelerated_entries(table, reference_name, tree, params, output))
            }
        }
    } else {
        None
    };
    let mut pending = optimised;
    let (mut scored, mut physical_filter) = if ordered.is_some() {
        // The ordered interval supplies candidates. The complete predicate still filters them before the slice counts a row.
        (ScoredInput::All, predicate.clone())
    } else if pending.is_some() {
        (ScoredInput::entries(Vec::new(), score_bearing_filter), None)
    } else {
        // Access classification precedes runtime constant binding. If lowering declines a search composition, its search leaves still require the mixed executor; an ordinary scalar filter cannot execute them.
        let access = match &block.access {
            AccessPathPlan::OperatorTree { .. } if score_bearing_filter => &AccessPathPlan::Hybrid,
            access => access,
        };
        match access {
            AccessPathPlan::Row | AccessPathPlan::Sequential => {
                (ScoredInput::All, predicate.clone())
            }
            AccessPathPlan::Hybrid => {
                let rows = match stmt.r#where.as_ref() {
                    Some(filter) => {
                        pending = Some(Box::new(move || {
                            execute_mixed_where(
                                context,
                                relation,
                                filter,
                                params,
                                ctes,
                                output.exhaustive(),
                            )
                            .map(Into::into)
                        }));
                        ScoredInput::entries(
                            Vec::new(),
                            uqa_sql::semantics::contains_retrieval(filter),
                        )
                    }
                    None => ScoredInput::All,
                };
                (rows, None)
            }
            AccessPathPlan::OperatorTree { .. } | AccessPathPlan::Bitmap => {
                let rows = match stmt.r#where.as_ref() {
                    Some(filter_expr @ ScalarExpr::Func { name, args, .. })
                        if uqa_sql::registry::operator_call(filter_expr).is_some() =>
                    {
                        pending = Some(Box::new(move || {
                            retrieval
                                .function(
                                    table,
                                    reference_name,
                                    name,
                                    args,
                                    params,
                                    output.exhaustive(),
                                )
                                .map(Into::into)
                        }));
                        ScoredInput::entries(
                            Vec::new(),
                            uqa_sql::semantics::contains_retrieval(filter_expr),
                        )
                    }
                    // The planner may optimistically choose the operator-tree
                    // access class for a predicate that the posting-list IR
                    // cannot represent (for example `IS NULL`, arithmetic, or
                    // a subquery). Keep it inside the same physical query
                    // pipeline as a relational Filter over the table scan.
                    Some(_) | None => ScoredInput::All,
                };
                let filter = matches!(rows, ScoredInput::All)
                    .then(|| predicate.clone())
                    .flatten();
                (rows, filter)
            }
        }
    };

    let (source_schema, metadata_projection) = read_projection(
        context,
        stmt,
        bound_relation,
        ctes,
        table_snapshot,
        physical_filter.as_ref(),
    )?;

    let facets = facet_projection_fields(&stmt.projections)?;
    if let Some(fields) = &facets {
        if let Some(field) = fields.iter().find(|field| {
            !table_snapshot
                .columns
                .iter()
                .any(|column| column.name == **field)
        }) {
            return Err(SQLError::UnknownColumn(field.clone()));
        }
    }

    let table_state = context.scans.tables.table(table)?;
    let overlay = || {
        if ctes.reads_command_overlay() {
            context.scans.tables.command_overlay_changes(table)
        } else {
            Ok(None)
        }
    };
    let mut access = match &scored {
        ScoredInput::All => crate::cumulative::access::ScanSource::Heap,
        ScoredInput::Candidates(ids) => ids.source.clone(),
        ScoredInput::Entries { .. } => crate::cumulative::access::ScanSource::Direct,
    };
    let allow_candidates = ordered.is_none() && !matches!(block.access, AccessPathPlan::Sequential);
    // A filter that names its rows by `_doc_id` or by an integer primary key whose values are the rows' identities reads only those of them that exist and evaluates the whole filter on them.
    if allow_candidates && matches!(scored, ScoredInput::All) {
        if let Some((identities, source)) = physical_filter.as_ref().and_then(|filter| {
            crate::query::key_candidates::key_selection(
                filter,
                params,
                crate::query::key_candidates::IdentityColumns::new(
                    &table_snapshot.columns,
                    table_state.maps_integer_keys(),
                    |name| name,
                ),
            )
        }) {
            let serializable = context.scans.tables.serializable_read(table)?;
            let changes = overlay()?;
            let documents = table_state.read_documents();
            let mut entries = Vec::with_capacity(identities.len());
            for doc_id in identities {
                let changed = changes
                    .as_ref()
                    .map(|changes| changes.change_presence(doc_id))
                    .transpose()
                    .map_err(|error| {
                        crate::storage_errors::storage_error(
                            "probe a changed document identity",
                            &error,
                        )
                    })?
                    .flatten();
                let present = match changed {
                    Some(present) => present,
                    None => documents.contains_doc_id(doc_id).map_err(|error| {
                        crate::storage_errors::storage_error(
                            "probe a named document identity",
                            &error,
                        )
                    })?,
                };
                if present {
                    entries.push(doc_id);
                } else if let Some(serializable) = serializable.as_ref() {
                    // The read of a named identity that holds no row still depends on that identity; the source observes the rows it returns.
                    serializable.observe_row(doc_id)?;
                }
            }
            drop(documents);
            access = source;
            let bytes = context.scans.runtime.work_mem_bytes()?;
            let ids = crate::query::SelectedIds::from_sorted(
                entries,
                bytes,
                context.scans.runtime.cancellation,
            )?;
            scored = ScoredInput::Candidates(ids.with_source(access.clone()).into_heap_order(
                table_state.as_ref(),
                changes.as_ref(),
                bytes,
            )?);
        }
    }
    if allow_candidates && matches!(scored, ScoredInput::All) {
        if let Some(filter) = physical_filter.as_ref() {
            let candidates = crate::query::index_candidates::IndexCandidates {
                reads: context.scans.tables,
                table,
                columns: &table_snapshot.columns,
                visible: &str::to_owned,
                params,
                command_visible: ctes.reads_command_overlay(),
                cancellation: &context.scans.runtime.cancellation_token(),
                bytes: context.scans.runtime.work_mem_bytes()?,
            };
            let selected = match &equality {
                Some(probe) => candidates.probe(probe)?,
                None => candidates.select(filter)?,
            };
            if let Some(identities) = selected {
                access = identities.source.clone();
                let changes = overlay()?;
                scored = ScoredInput::Candidates(identities.into_heap_order(
                    table_state.as_ref(),
                    changes.as_ref(),
                    context.scans.runtime.work_mem_bytes()?,
                )?);
            }
        }
    }
    let ordered_primary_key = integer_primary_key(table_snapshot);
    let ordered_primary_key = match ordered_primary_key {
        Some(key) if identities_follow_keys(table_state.as_ref())? => Some(key.to_owned()),
        _ => None,
    };
    let column_metadata = |name: &String| {
        let definition = table_snapshot
            .columns
            .iter()
            .find(|column| column.name == *name);
        (
            name.clone(),
            definition.map(|column| column.ty.clone()),
            definition.and_then(|column| column.collation_oid),
        )
    };
    // A pushed predicate reads the stored fields alone. A column the scan attaches from row metadata is left to the residual filter, which sees the whole row.
    let stored_fields = source_schema
        .iter()
        .filter(|name| {
            !crate::query::scored_input::is_attached_metadata_column(name, &table_snapshot.columns)
        })
        .cloned()
        .collect::<Vec<_>>();
    let stored_schema = crate::RowSchema::with_column_metadata(
        Some(qualifier),
        stored_fields.iter().map(column_metadata),
    );
    let (pushed_predicate, residual_filter) =
        split_projected_filter(physical_filter.take(), &stored_schema, params)?;
    physical_filter = residual_filter;
    let cutoff =
        post_retrieval_top_k.filter(|_| pushed_predicate.is_none() && physical_filter.is_none());
    if let Some(top_k) = cutoff {
        scored.retain_top_scores_with_ties(top_k);
    }
    let lock_origin = if ctes.lock_identities.emit {
        let storage_name = catalog
            .table_name_resolved(&resolution, table)?
            .unwrap_or_else(|| table.to_string());
        Some((
            crate::RowLockName::from(qualifier),
            crate::RowLockName::from(storage_name),
        ))
    } else {
        None
    };
    let recheck_pins = lock_origin
        .as_ref()
        .and_then(|(origin_qualifier, storage_name)| {
            ctes.recheck_docs_for_scan(origin_qualifier, storage_name)
        });
    // An access path that yields row identities needs the documents only for the projected fields. When the table's indexes hold all of them, the rows are projected from the index entries. A row-locking read and a pinned recheck read the current documents.
    let indexed_candidates = equality.is_some() && matches!(scored, ScoredInput::Candidates(_));
    let index_only = (pending.is_some() || ordered.is_some() || indexed_candidates)
        && crate::query::table_read::can_project_index(
            context.scans.tables,
            table,
            &table_state,
            &source_schema,
            ctes.lock_identities.emit,
        )?;
    if let Some(range) = &ordered {
        access = range.read.source.clone();
    }
    let statistics = context
        .scans
        .tables
        .scan_statistics(table_state.as_ref(), access)?;
    let keeps_key_order = traversal == IndexTraversal::Ordered && ordered_primary_key.is_some();
    let source = ScoredDocumentSource::new_configured(
        table,
        table_state,
        scored,
        source_schema,
        ordered_primary_key,
        pushed_predicate.map(|predicate| predicate.observe_filter(ctes.scan_observation())),
        crate::query::scored_input::ScoredSourceAttributes::for_scan(
            None,
            metadata_projection,
            context.scans.tables.generated_catalog(),
        ),
    )
    .with_scan_batch_bytes(context.scans.runtime.work_mem_bytes()?)
    .with_index_read_control(context.scans.tables.index_read_control()?)
    .with_index_only(index_only)
    .with_tuple_header_projection(ctes.tuple_header_projection)
    .with_scan_statistics(statistics)
    .with_serializable_read(context.scans.tables.serializable_read(table)?)
    .with_table_oid(crate::catalog::projection::snapshot_table_relation_oid(
        &catalog,
        &resolution,
        table,
    )?)
    .with_qualifier(qualifier)
    .with_row_type(qualifier, schema.whole_row_type(qualifier).cloned())?
    .with_lock_origin(lock_origin);
    let source = if let Some(range) = ordered {
        source.with_ordered_index(range.read.cursor, range.key, range.descending)
    } else {
        source
    };
    let source = if open_document {
        source.without_wildcard_columns()
    } else {
        source
    };
    let diagnostics = context.scans.runtime.diagnostics;
    let order = if pending.is_some() && !score_bearing_filter && !keeps_key_order {
        DeferredOrder::Heap(overlay()?)
    } else {
        DeferredOrder::Retrieval(cutoff)
    };
    let build = |observation| {
        crate::query::scored_input::defer_entries(
            source.with_projection_observation(observation),
            pending,
            order,
            recheck_pins,
        )
    };
    let scan = if facets.is_some() {
        "Facet Scan"
    } else {
        crate::query::diagnostics::RELATION_SCAN
    };
    let slot = ctes.measured_input();
    let source = if index_only {
        diagnostics.observe_index_projection(scan, slot, build)?
    } else {
        diagnostics.observe_input(build(None)?, scan, slot)?
    };
    if let Some(fields) = &facets {
        return build_facet_output(
            context,
            source,
            physical_filter,
            FacetExecution {
                fields,
                params,
                ctes,
                output_mode,
            },
        );
    }
    let (source, columns) = crate::physical::construction::OperatorBuild::run(source, |source| {
        expand_from_star_columns(
            projection_columns(&stmt.projections),
            &stmt.projections,
            source.row_schema(),
        )
    })?;
    execute_query_block_operator_output(
        context.relational,
        source,
        physical_filter.as_ref(),
        stmt,
        block,
        params,
        ctes,
        columns,
        output_mode,
    )
}

/// Compile every independently supported top-level conjunct into the storage
/// projection. A subquery or another unsupported residual must not force
/// otherwise positional predicates back through the row scalar evaluator.
fn split_projected_filter(
    predicate: Option<ScalarExpr>,
    source_schema: &crate::RowSchema,
    params: &[SQLParam],
) -> Result<(Option<crate::ProjectedPredicate>, Option<ScalarExpr>), SQLError> {
    let Some(predicate) = predicate else {
        return Ok((None, None));
    };
    if expression_references_tableoid(&predicate) {
        return Ok((None, Some(predicate)));
    }
    if reads_stored_fields_only(&predicate, source_schema) {
        if let Some(compiled) =
            crate::ProjectedPredicate::compile_with_schema(&predicate, source_schema, params)?
        {
            return Ok((Some(compiled), None));
        }
    }
    if !matches!(predicate, ScalarExpr::And(_)) {
        return Ok((None, Some(predicate)));
    }

    let mut projected = Vec::new();
    let mut residual = Vec::new();
    for conjunct in flatten_and_filter_parts(&predicate) {
        if !expression_references_tableoid(conjunct)
            && reads_stored_fields_only(conjunct, source_schema)
            && crate::ProjectedPredicate::compile_with_schema(conjunct, source_schema, params)?
                .is_some()
        {
            projected.push(conjunct.clone());
        } else {
            residual.push(conjunct.clone());
        }
    }
    let projected = match combine_filter_parts(projected) {
        Some(expression) => Some(
            crate::ProjectedPredicate::compile_with_schema(&expression, source_schema, params)?
                .ok_or_else(|| {
                    SQLError::Internal(
                        "individually compiled projected predicates could not be combined".into(),
                    )
                })?,
        ),
        None => None,
    };
    Ok((projected, combine_filter_parts(residual)))
}

fn expression_references_tableoid(expression: &ScalarExpr) -> bool {
    let mut columns = std::collections::BTreeSet::new();
    expression.collect_columns(&mut columns) && columns.contains(TABLE_OID_COLUMN)
}

fn integer_primary_key(table: &crate::catalog::CatalogTableSnapshot) -> Option<&str> {
    table
        .columns
        .iter()
        .find(|column| column.primary_key && column.ty.is_integer())
        .map(|column| column.name.as_str())
}

#[derive(PartialEq, Eq)]
pub(super) enum IndexTraversal {
    Membership,
    Ordered,
    Point,
}

pub(super) struct DirectIndex<'a> {
    pub key: crate::query::table_read::ScanIndex<'a>,
    field: &'a str,
    predicate: &'a uqa_core::Predicate,
}

impl<'a> DirectIndex<'a> {
    pub fn selected(tree: &'a uqa_operators::OperatorTree) -> Option<Self> {
        use crate::query::table_read::ScanIndex;
        use uqa_operators::OperatorTree;
        match tree {
            OperatorTree::IndexScan {
                index_name,
                field,
                predicate,
            } => Some(Self {
                key: ScanIndex::Catalog(index_name),
                field,
                predicate,
            }),
            OperatorTree::Filter {
                field,
                predicate,
                source: None,
            } => Some(Self {
                key: ScanIndex::Field(field),
                field,
                predicate,
            }),
            _ => None,
        }
    }

    pub fn traversal<S: Clone>(
        &self,
        context: &SourceContext<'_, S>,
        stmt: &QueryBlockPlan,
        params: &[SQLParam],
        ctes: &CTEScope<S>,
        schema: &crate::RowSchema,
        table: &crate::catalog::CatalogTableSnapshot,
    ) -> Result<IndexTraversal, SQLError> {
        if matches!(self.predicate, uqa_core::Predicate::Equals(_)) {
            return Ok(IndexTraversal::Point);
        }
        if !stmt.order_by.is_empty()
            && integer_primary_key(table) == Some(self.field)
            && crate::query::statement::directional_support::orders_by_key(
                context.ctes.routines,
                stmt,
                params,
                ctes,
                schema,
                self.field,
                context.ctes.production_resources()?.control(),
            )?
        {
            return Ok(IndexTraversal::Ordered);
        }
        Ok(IndexTraversal::Membership)
    }
}

/// Whether a scan in identity order reads the rows of `table` in integer key order: the table maps its keys to identities and holds no row at an identity no key names, all of which lie above the identities keys name.
pub(super) fn identities_follow_keys(
    table: &dyn crate::query::table_read::TableRead,
) -> Result<bool, SQLError> {
    if !table.maps_integer_keys() {
        return Ok(false);
    }
    let unmapped = table
        .read_documents()
        .next_doc_ids(
            Some(uqa_sql::semantics::key_identity::KEY_IDENTITY_LIMIT - 1),
            1,
        )
        .map_err(|error| {
            crate::storage_errors::storage_error("probe identities no key names", &error)
        })?;
    Ok(unmapped.is_empty())
}

/// Whether every column `expression` reads is one of the stored fields a pushed predicate sees. A column the scan attaches from row metadata, or the `_meta` namespace, is left to the residual filter.
fn reads_stored_fields_only(expression: &ScalarExpr, stored: &crate::RowSchema) -> bool {
    let mut stored_only = true;
    expression.visit(&mut |node| match node {
        ScalarExpr::Column(column) => stored_only &= stored.has_unqualified_column(column),
        ScalarExpr::QualifiedColumn { qualifier, column } => {
            stored_only &= stored.has_qualified_column(qualifier, column);
        }
        _ => {}
    });
    stored_only
}

/// Keep explicit hidden-column demands even when a whole-row or correlated expression also requires every declared field. The physical row retains declaration order; unresolved output aliases never become input columns.
fn selected_source_columns(
    table_columns: Vec<String>,
    projection: Option<&SourceProjection>,
    schema: &crate::RowSchema,
    open_document: bool,
) -> Vec<String> {
    let Some(projection) = projection else {
        return table_columns;
    };
    let mut requested = projection
        .requested_columns()
        .filter(|column| open_document || schema.has_unqualified_column(column))
        .collect::<std::collections::BTreeSet<_>>();
    let mut selected = Vec::new();
    for column in table_columns {
        if projection.contains(&column) {
            requested.remove(column.as_str());
            selected.push(column);
        }
    }
    selected.extend(requested.into_iter().map(str::to_owned));
    selected
}

#[cfg(test)]
mod tests;

pub(super) fn read_projection<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    stmt: &QueryBlockPlan,
    bound: BoundSingleRelation<'_>,
    ctes: &CTEScope<S>,
    table: &crate::catalog::CatalogTableSnapshot,
    physical_filter: Option<&ScalarExpr>,
) -> Result<
    (
        Vec<String>,
        uqa_sql::plan::source_projection::RelationMetadataProjection,
    ),
    SQLError,
> {
    let qualifier = bound.relation.qualifier;
    let schema = bound.schema;
    let columns = &table.columns;
    let open_document = columns.is_empty() && !table.columns_declared;
    let source_projection = if let Some(source) = stmt.from.as_ref() {
        context
            .planning
            .column_prune_with_filter(stmt, source, physical_filter, ctes, Some(schema))?
            .and_then(|prune| prune.get(qualifier).cloned())
    } else {
        None
    };
    let metadata_projection = source_projection
        .as_ref()
        .map(SourceProjection::metadata)
        .unwrap_or_default();
    let bound_columns = match stmt.from.as_ref() {
        Some(uqa_sql::plan::SourcePlan::Table { bound_columns, .. }) => bound_columns.as_deref(),
        _ => None,
    };
    let table_columns = uqa_sql::semantics::bound_source_column_names(
        columns.iter().map(|column| column.name.clone()).collect(),
        bound_columns,
    )?;
    let source_schema = selected_source_columns(
        table_columns,
        source_projection.as_ref(),
        schema,
        open_document,
    );

    Ok((source_schema, metadata_projection))
}
