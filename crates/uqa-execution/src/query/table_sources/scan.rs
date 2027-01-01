//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//
//! Demand-driven local and materialized table scans.

use super::TableScanContext;
use crate::query::{
    local_table::{
        table_lock_origin_with_control, HierarchyRowSource, LocalTableRowSource,
        LocalTableScanConfig,
    },
    CTEScope,
};
use uqa_core::{
    memory::{ProductionControl, ProductionMap, ProductionVec},
    Value,
};
mod schema;
pub(in crate::query) mod subquery;
use schema::{append_scan_metadata, projected_scan_schema_with_control};
use uqa_sql::{
    plan::{
        source_projection::{ColumnPrune, QualifierFilters, SourceProjection},
        SourcePlan,
    },
    semantics::{
        source_filters::{has_filters_for_qualifier, qualifier_filter_with_control},
        TABLE_OID_COLUMN,
    },
    SQLError, SQLParam,
};
type StreamingLocalTableScan<'a> = (Box<dyn crate::PhysicalOperator + 'a>, bool);

#[derive(Clone, Copy)]
pub(in crate::query) enum ScanColumns<'a> {
    Query(
        Option<&'a ColumnPrune>,
        Option<u16>,
        Option<&'a crate::query::measurement::ScanObservation>,
    ),
    /// Policies bind to every declared column under its original name, independently of the query's projection.
    PolicyRow {
        requested: Option<&'a SourceProjection>,
        lock_qualifier: &'a str,
    },
}

impl<'a> ScanColumns<'a> {
    fn requested(self, qualifier: &str) -> Option<&'a SourceProjection> {
        match self {
            Self::Query(prune, ..) => prune.and_then(|prune| prune.get(qualifier)),
            Self::PolicyRow { requested, .. } => requested,
        }
    }
}

pub fn try_streaming_local_table_scan<'a, S: Clone>(
    context: TableScanContext<'_>,
    source: &SourcePlan,
    ctes: &CTEScope<S>,
    prune: Option<&ColumnPrune>,
    filters: Option<&QualifierFilters>,
    params: &[SQLParam],
) -> Result<Option<StreamingLocalTableScan<'a>>, SQLError> {
    try_streaming_local_table_scan_with_control(
        context,
        source,
        ctes,
        prune,
        filters,
        params,
        &ProductionControl::uncontrolled(),
    )
}

pub fn try_streaming_local_table_scan_with_control<'a, S: Clone>(
    context: TableScanContext<'_>,
    source: &SourcePlan,
    ctes: &CTEScope<S>,
    prune: Option<&ColumnPrune>,
    filters: Option<&QualifierFilters>,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Option<StreamingLocalTableScan<'a>>, SQLError> {
    local_scan(
        context,
        source,
        ctes,
        ScanColumns::Query(prune, None, None),
        filters,
        params,
        None,
        control,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "the query scan borrows the statement's subquery arena when available"
)]
#[expect(
    clippy::too_many_lines,
    reason = "preserves source schema and row identity"
)]
pub(in crate::query) fn local_scan<'a, S: Clone>(
    context: TableScanContext<'_>,
    source: &SourcePlan,
    ctes: &CTEScope<S>,
    demand: ScanColumns<'_>,
    filters: Option<&QualifierFilters>,
    params: &[SQLParam],
    runtime: Option<&subquery::Runtime<'a, '_, S>>,
    control: &ProductionControl<'_>,
) -> Result<Option<StreamingLocalTableScan<'a>>, SQLError> {
    control.check()?;
    let SourcePlan::Table {
        scan_column_aliases: _,
        executable_query: _,
        name,
        qualifier,
        alias,
        column_aliases,
        bound_columns,
        include_descendants,
    } = source
    else {
        return Ok(None);
    };
    let qualifier = alias.as_deref().unwrap_or(qualifier);
    if let Some(materialized) = ctes.materialized_for_scan(name) {
        if has_filters_for_qualifier(filters, qualifier) {
            return Ok(None);
        }
        let scan = materialized.into_operator_with_control(control)?;
        let selection = crate::ColumnSelection::with_scan_projection_with_control(
            scan,
            qualifier,
            column_aliases,
            demand.requested(qualifier),
            ctes.lock_identities.emit,
            control,
        )?;
        return Ok(Some((selection, false)));
    }
    let catalog = ctes.catalog_read_view()?;
    let resolution = ctes.relation_name_resolution_with_control(control)?;
    if catalog
        .view_resolved_with_control(&resolution, name, control)?
        .is_some()
        || catalog
            .foreign_table_resolved_with_control(&resolution, name, control)?
            .is_some()
    {
        return Ok(None);
    }
    let Some(root_name) = catalog.table_name_resolved_with_control(&resolution, name, control)?
    else {
        return Ok(None);
    };
    let root_table = catalog
        .table_resolved_with_control(&resolution, &root_name, control)?
        .ok_or_else(|| SQLError::UnknownTable(name.clone()))?;
    let wanted = demand.requested(qualifier);
    let policy_row = matches!(demand, ScanColumns::PolicyRow { .. });
    let lock_qualifier = match demand {
        ScanColumns::Query(..) => qualifier,
        ScanColumns::PolicyRow { lock_qualifier, .. } => lock_qualifier,
    };
    let metadata = wanted.map(SourceProjection::metadata).unwrap_or_default();
    let table_columns = uqa_sql::semantics::bound_source_column_names_with_control(
        root_table.columns.iter().map(|column| column.name.as_str()),
        bound_columns.as_deref(),
        control,
    )?;
    if column_aliases.len() > table_columns.len() {
        return Err(SQLError::Routine {
            sqlstate: "42P10".into(),
            message: format!(
                "table \"{qualifier}\" has {} columns available but {} columns specified",
                table_columns.len(),
                column_aliases.len()
            ),
        });
    }
    let open_document = root_table.columns.is_empty() && !root_table.columns_declared;
    let mut selected = ProductionVec::new(*control);
    for column in table_columns.iter() {
        selected.push_copy(column.as_str())?;
    }
    if open_document {
        if let Some(wanted) = wanted {
            for field in requested_document_fields(wanted) {
                selected.push_copy(field)?;
            }
        }
    }
    // Aliases retain their declaration positions even when a projection omits preceding fields.
    let mut visible_names = ProductionMap::new(*control);
    let mut columns = ProductionVec::new(*control);
    let mut schema = ProductionVec::new(*control);
    for (position, physical) in selected.iter().enumerate() {
        let visible = column_aliases
            .get(position)
            .map_or(*physical, String::as_str);
        visible_names.insert_copy(*physical, visible)?;
        if policy_row || wanted.is_none_or(|wanted| wanted.contains(visible)) {
            columns.push_produced(control.copy_text(physical)?)?;
            schema.push_produced(control.copy_text(visible)?)?;
        }
    }
    let requested_attribute = |name: &str| {
        policy_row
            || wanted.is_some_and(|wanted| wanted.requested_columns().any(|field| field == name))
    };
    let include_table_oid = requested_attribute(TABLE_OID_COLUMN)
        && !schema.iter().any(|visible| visible == TABLE_OID_COLUMN);
    for attribute in uqa_sql::schema::columns::SystemAttribute::ROW_ATTRIBUTES {
        let name = attribute.name();
        if name != TABLE_OID_COLUMN
            && requested_attribute(name)
            && !schema.iter().any(|visible| visible == name)
        {
            columns.push_produced(control.copy_text(name)?)?;
            schema.push_produced(control.copy_text(name)?)?;
        }
    }
    if include_table_oid {
        schema.push_produced(control.copy_text(TABLE_OID_COLUMN)?)?;
    }
    let columns = columns.finish()?;
    let schema = schema.finish()?;
    let identity = uqa_core::RelationIdentity::try_borrowed_reference(&root_name)
        .map_err(|error| SQLError::Internal(error.to_string()))?
        .identity_with_control(uqa_core::RelationName::decoded("public"), control)?;
    let row_type = root_table
        .catalog_oids
        .row_type_reference_with_control(&identity, control)?;
    let mut physical_schema = projected_scan_schema_with_control(
        qualifier,
        &columns,
        &schema,
        &root_table.columns,
        include_table_oid,
        row_type.as_deref(),
        control,
    )?;
    if open_document {
        physical_schema = crate::RowSchema::with_wildcard_hidden_positions_with_control(
            &physical_schema,
            0..schema.len(),
            control,
        )?;
    }
    physical_schema = append_scan_metadata(&physical_schema, qualifier, metadata, control)?;
    let table_names = catalog.hierarchy_scan_tables_with_control(
        &resolution,
        name,
        *include_descendants,
        control,
    )?;
    let mut sources = ProductionVec::new(*control);
    let mut filter_pushed = false;
    for table_name in table_names.iter() {
        control.check()?;
        let table = context.tables.table(table_name)?;
        let table_snapshot = catalog
            .table_resolved_with_control(&resolution, table_name, control)?
            .ok_or_else(|| SQLError::UnknownTable(table_name.clone()))?;
        let column_definitions = table_snapshot.columns.clone();
        let lock_origin = table_lock_origin_with_control(
            &catalog,
            &resolution,
            table_name,
            lock_qualifier,
            ctes.lock_identities.emit,
            control,
        )?;
        // Candidate selection and row evaluation must share the selected SQL operand types. A lossy column cast cannot use an index over the uncast values.
        let predicate_expression = qualifier_filter_with_control(filters, qualifier, control)?
            .map(|predicate| {
                uqa_sql::bind_type_introspection_owned(
                    predicate,
                    &physical_schema,
                    params,
                    None,
                    control,
                )
            })
            .transpose()?;
        let predicate = predicate_expression
            .as_ref()
            .filter(|predicate| !expression_references_tableoid(predicate))
            .map(|predicate| {
                crate::ProjectedPredicate::compile_bound_with_control(
                    predicate,
                    &physical_schema,
                    params,
                    control,
                )
            })
            .transpose()?
            .flatten()
            .map(|predicate| {
                predicate.observe_filter(match demand {
                    ScanColumns::Query(_, _, observation) => {
                        observation.or_else(|| ctes.scan_observation())
                    }
                    ScanColumns::PolicyRow { .. } => None,
                })
            });
        filter_pushed |= predicate.is_some();
        let recheck_pins = lock_origin
            .as_ref()
            .and_then(|(origin_qualifier, storage_name)| {
                ctes.recheck_docs_for_scan(origin_qualifier, storage_name)
            });
        // A filter that names its rows by identity, or by an integer primary key whose values are the identities, reads only those rows, from storage or from the changes above it, instead of scanning the table.
        let seek_keys = recheck_pins.is_none()
            && !filters.is_some_and(|local| local.uses_sequential_scan(qualifier));
        let mut candidates = if seek_keys {
            predicate_expression.as_ref().and_then(|filter| {
                crate::query::key_candidates::key_selection(
                    filter,
                    params,
                    crate::query::key_candidates::IdentityColumns::new(
                        &column_definitions,
                        table.maps_integer_keys(),
                        |name| visible_names.get(name).copied().unwrap_or(name),
                    ),
                )
            })
        } else {
            None
        }
        .map(|(ids, source)| {
            crate::query::SelectedIds::from_sorted(
                ids,
                context.runtime.work_mem_bytes()?,
                &context.runtime.cancellation_token(),
            )
            .map(|selected| selected.with_source(source))
        })
        .transpose()?;
        if candidates.is_none() && seek_keys {
            if let Some(filter) = &predicate_expression {
                candidates = crate::query::index_candidates::IndexCandidates {
                    reads: context.tables,
                    table: table_name,
                    columns: &column_definitions,
                    visible: &|name| visible_names.get(name).copied().unwrap_or(name).to_owned(),
                    params,
                    command_visible: ctes.reads_command_overlay(),
                    cancellation: &context.runtime.cancellation_token(),
                    bytes: context.runtime.work_mem_bytes()?,
                }
                .select(filter)?;
            }
        }
        let command_changes = if ctes.reads_command_overlay() {
            context.tables.command_overlay_changes(table_name)?
        } else {
            None
        };
        if let Some(ids) = candidates.take() {
            candidates = Some(ids.into_heap_order(
                table.as_ref(),
                command_changes.as_ref(),
                context.runtime.work_mem_bytes()?,
            )?);
        }
        let estimated_cardinality = match &candidates {
            Some(candidates) => u64::try_from(candidates.len()).unwrap_or(u64::MAX),
            None => context.tables.table_row_estimate(table_name)?,
        };
        let table_oid =
            include_table_oid.then(|| Value::Int(i64::from(table_snapshot.catalog_oids.relation)));
        let runtime_key = if table_names.len() == 1 && candidates.is_none() && seek_keys {
            match (runtime, predicate_expression.as_deref()) {
                (Some(runtime), Some(_)) => runtime
                    .bind(
                        table_snapshot,
                        table.maps_integer_keys(),
                        table_name,
                        &catalog,
                        &|name, field| visible_names.get(name).copied().unwrap_or(name) == field,
                        control,
                    )?
                    .map(|(field, probe)| (field, probe, runtime.diagnostics, runtime.reads)),
                _ => None,
            }
        } else {
            None
        };
        let index_only = if let Some((field, _, _, reads)) = &runtime_key {
            crate::query::table_read::field_projection(
                *reads,
                table_name,
                table_snapshot,
                field,
                &columns,
                ctes,
                control,
            )?
            .is_some_and(|(_, covered)| covered)
        } else {
            false
        };
        let ordered = match demand {
            ScanColumns::Query(_, Some(column), _)
                if table_names.len() == 1
                    && seek_keys
                    && candidates.is_none()
                    && runtime_key.is_none()
                    && !command_changes.as_ref().is_some_and(
                        crate::query::document_changes::DocumentChanges::has_changes,
                    ) =>
            {
                Some(column)
            }
            _ => None,
        };
        let name = control.copy_text(table_name)?;
        let copied_columns = crate::query::copy_names(&columns, control)?;
        let copied_schema = crate::query::copy_names(&schema, control)?;
        let (table_name, name_memory) = name.into_parts();
        let (columns, column_memory) = copied_columns.into_parts();
        let (schema, schema_memory) = copied_schema.into_parts();
        let config = control.finish(
            LocalTableScanConfig {
                generated: context.tables.generated_catalog(),
                tuple_header_projection: ctes.tuple_header_projection,
                cancellation: context.runtime.cancellation_token(),
                serializable: context.tables.serializable_read(&table_name)?,
                table_name,
                table,
                column_definitions,
                columns,
                schema,
                physical_schema: physical_schema.clone(),
                metadata,
                table_oid,
                predicate,
                estimated_cardinality,
                lock_origin,
                recheck_pins,
                candidates,
                command_changes,
            },
            control.combine(control.combine(name_memory, column_memory), schema_memory),
        )?;
        let batch_bytes = context.runtime.work_mem_bytes()?;
        let read_control = context.tables.index_read_control()?;
        if let Some((_, probe, diagnostics, tables)) = runtime_key {
            let slot = ctes.measured_input();
            let resources = control.capture();
            let operator =
                crate::query::deferred::DeferredOperator::from_bound_schema_with_control(
                    Some(physical_schema.clone()),
                    move || {
                        let (mut config, memory) = config.into_parts();
                        let access = if let Some(ids) = probe()? {
                            config.estimated_cardinality = ids.len() as u64;
                            config.candidates = Some(ids);
                            "Index Scan"
                        } else {
                            "Table Scan"
                        };
                        let covering = index_only && config.candidates.is_some();
                        let control = resources.control();
                        let input =
                            LocalTableRowSource::from_produced(control.finish(config, memory)?)
                                .with_scan_statistics(tables)?
                                .with_read_control(read_control)
                                .with_scan_batch_bytes(batch_bytes);

                        let build = move |observation| -> Result<
                            Box<dyn crate::PhysicalOperator + '_>,
                            SQLError,
                        > {
                            let input = input.with_candidate_projection(covering, observation);
                            Ok(crate::TableScan::boxed_with_control(
                                input.into_boxed(&control)?,
                                &control,
                            )?)
                        };
                        if covering {
                            diagnostics.observe_index_projection(access, slot, build)
                        } else {
                            diagnostics.observe_input(build(None)?, access, slot)
                        }
                    },
                    control,
                )?;
            return Ok(Some((operator, filter_pushed)));
        }
        let source = LocalTableRowSource::from_produced(config)
            .with_access(context.tables, ordered)?
            .with_read_control(read_control)
            .with_scan_batch_bytes(batch_bytes);
        sources.push_produced(control.finish(source, control.empty_reservation())?)?;
    }
    let sources = sources.finish()?;
    let source: Box<dyn crate::RowSource> = if sources.len() == 1 {
        let (mut sources, _memory) = sources.into_parts();
        sources
            .pop()
            .expect("single-table scan owns its source")
            .into_boxed(control)?
    } else {
        HierarchyRowSource::boxed_with_control(sources, control)?
    };
    Ok(Some((
        crate::TableScan::boxed_with_control(source, control)?,
        filter_pushed,
    )))
}

fn expression_references_tableoid(expression: &crate::ScalarExpr) -> bool {
    let mut references = false;
    let projectable = expression
        .try_visit_columns(&mut |column| {
            references |= column == TABLE_OID_COLUMN;
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap_or_else(|never| match never {});
    projectable && references
}

fn requested_document_fields(projection: &SourceProjection) -> impl Iterator<Item = &str> {
    let metadata = projection.metadata();
    projection
        .requested_columns()
        .filter(move |column| match *column {
            name if uqa_sql::schema::columns::SystemAttribute::from_name(name).is_some() => false,
            uqa_sql::semantics::DOC_ID_COLUMN => !metadata.includes_doc_id(),
            uqa_sql::semantics::SCORE_COLUMN => !metadata.includes_score(),
            _ => true,
        })
}

#[cfg(test)]
fn projected_scan_schema(
    qualifier: &str,
    columns: &[String],
    visible: &[String],
    definitions: &[uqa_sql::ast::ColumnDef],
    include_table_oid: bool,
    row_type: Option<uqa_sql::ast::CompositeTypeReference>,
) -> Result<crate::RowSchema, SQLError> {
    projected_scan_schema_with_control(
        qualifier,
        columns,
        visible,
        definitions,
        include_table_oid,
        row_type.as_ref(),
        &ProductionControl::uncontrolled(),
    )
}

#[cfg(test)]
mod tests;
