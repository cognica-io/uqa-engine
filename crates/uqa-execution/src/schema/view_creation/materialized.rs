//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Materialized-view source execution and snapshot replacement lifecycle.
use super::{
    context::{ViewCreationContext, ViewCreationTransactions},
    publication,
    registration::reject_regrole_constants,
    MaterializedViewRegistration,
};
use crate::catalog::view::{StoredView, StoredViewKind};
use crate::row_locks::{
    binding::{bind_relation, RelationBinding},
    RelationLockMode,
};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::RelationPersistence,
    catalog::{resolution::RelationKind, stored_view::MaterializedViewRow},
    plan::QueryPlan,
    schema::table_creation::{create_table_as_columns, existing_create_as_target},
    semantics::sets::placement_scope::SetPlacementScope,
    RowSchema, SQLError, SQLParam,
};

fn materialized_rows(
    result: &uqa_sql::SQLResult,
    output_columns: &[String],
) -> Result<Vec<MaterializedViewRow>, SQLError> {
    if result.columns.len() != output_columns.len() {
        return Err(SQLError::Internal(format!(
            "materialized-view query schema width {} changed to {} during execution",
            output_columns.len(),
            result.columns.len()
        )));
    }
    result
        .rows
        .iter()
        .enumerate()
        .map(|(row_index, _)| {
            output_columns
                .iter()
                .enumerate()
                .map(|(column_index, column)| {
                    result
                        .value_at(row_index, column_index)
                        .cloned()
                        .map(|value| (column.clone(), value))
                        .ok_or_else(|| {
                            SQLError::Internal(format!(
                                "materialized-view row {row_index} is missing column {column_index}"
                            ))
                        })
                })
                .collect()
        })
        .collect()
}

/// REFRESH replaces stored rows and population state while preserving the relation's creation-time type and collation identities.
fn replace_materialized_rows(
    view: &mut StoredView,
    result: Option<&uqa_sql::SQLResult>,
) -> Result<(), SQLError> {
    let schema = view.materialized_schema()?;
    let rows = result.map_or_else(
        || Ok(Vec::new()),
        |result| materialized_rows(result, schema.columns()),
    )?;
    view.materialized_rows = rows;
    view.populated = result.is_some();
    Ok(())
}

fn skip_existing_materialized_view(
    context: &ViewCreationContext<'_>,
    name: &str,
    if_not_exists: bool,
) -> Result<bool, SQLError> {
    let resolved = if context
        .namespace
        .targets_temporary_namespace(name, RelationPersistence::Permanent)?
    {
        context.namespace.temporary_name(name)?
    } else {
        context.namespace.resolve_persistent_name(name)?
    };
    if context
        .names
        .relation_kind_at(&resolved)
        .map_err(|error| SQLError::Internal(format!("resolve relation `{resolved}`: {error}")))?
        .is_some()
    {
        if if_not_exists {
            context.namespace.skip_existing_relation(&resolved)?;
        }
        context
            .notices
            .push(existing_create_as_target(name, if_not_exists)?);
        return Ok(true);
    }
    Ok(false)
}

pub fn explain_existing_target(
    context: &ViewCreationContext<'_>,
    name: &str,
    if_not_exists: bool,
) -> Result<bool, SQLError> {
    context.catalog.synchronize().map_err(|error| {
        SQLError::Internal(format!("refresh materialized-view catalog: {error}"))
    })?;
    skip_existing_materialized_view(context, name, if_not_exists)
}

fn execute_materialized_source(
    context: &ViewCreationContext<'_>,
    plan: &QueryPlan,
    explained: Option<crate::query::measurement::ExplainedQuery<'_>>,
    params: &[SQLParam],
    output_columns: &[String],
) -> Result<Vec<MaterializedViewRow>, SQLError> {
    let optimized;
    let (executable, measurement) = if let Some(query) = explained {
        (query.plan, Some(query.measurement))
    } else {
        optimized = context.queries.optimize(plan)?;
        (optimized.as_ref(), None)
    };
    let result = context.queries.execute(executable, params, measurement)?;
    materialized_rows(&result, output_columns)
}

fn bind_materialized_view_query(
    context: &ViewCreationContext<'_>,
    plan: &mut QueryPlan,
    params: &[SQLParam],
) -> Result<RowSchema, SQLError> {
    context.bindings.lock_relations(plan)?;
    if context.bindings.bind_relations(plan)? {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "materialized views must not use temporary tables or views".into(),
        });
    }
    let schema = context.bindings.bind_routines(plan, params)?;
    context.bindings.bind_type_identities(plan)?;
    reject_regrole_constants(context, plan)?;
    Ok(schema)
}

pub fn register_materialized_view_plan(
    transactions: &dyn ViewCreationTransactions,
    registration: MaterializedViewRegistration<'_>,
) -> Result<Option<u64>, SQLError> {
    let MaterializedViewRegistration {
        name,
        placement,
        column_names,
        mut plan,
        explained,
        if_not_exists,
        with_no_data,
        options,
        params,
    } = registration;
    transactions.with_materialized_view_creation(Box::new(move |context| {
        context.catalog.synchronize().map_err(|error| {
            SQLError::Internal(format!("refresh materialized-view catalog: {error}"))
        })?;
        let owner = context.namespace.bind_owner()?;
        let query_schema = bind_materialized_view_query(context, &mut plan, params)?;
        // PostgreSQL analyzes the source before CreateTableAsRelExists, then builds the column list before DefineRelation checks schema CREATE and column validity.
        if skip_existing_materialized_view(context, name, if_not_exists)? {
            return Ok(None);
        }
        let columns = create_table_as_columns(&query_schema, column_names)?;
        // Re-resolve the original name and authority after namespace waits; skipped targets never retain a namespace dependency.
        let (name, persistence) = context
            .namespace
            .relation_target(name, RelationPersistence::Permanent)?;
        context.namespace.prepare_query_relation(
            context.routines,
            &columns,
            placement,
            persistence,
            &owner,
        )?;
        let materialized_column_collations = Some(
            (0..query_schema.len())
                .map(|index| query_schema.column_collation(index).unwrap_or(0))
                .collect(),
        );
        let output_columns = columns
            .into_iter()
            .map(|column| column.name)
            .collect::<Vec<_>>();
        context.namespace.retain_owner(&owner)?;
        context.namespace.ensure_create(&name)?;
        context.namespace.reserve_row_type_name(&name)?;
        let materialized_column_types = query_schema.column_types().to_vec();
        let materialized_rows = if with_no_data {
            Vec::new()
        } else {
            execute_materialized_source(context, &plan, explained, params, &output_columns)?
        };
        let affected_rows = u64::try_from(materialized_rows.len())
            .map_err(|_| SQLError::Internal("materialized-view row count exceeds u64".into()))?;
        let relation = RelationIdentity::from_legacy_name(&name).map_err(|error| {
            SQLError::Internal(format!("invalid materialized-view name: {error}"))
        })?;
        context.locks.prepare_definition_write()?;
        context.namespace.ensure_create(&name)?;
        let catalog_oids = super::registration::allocate_view_oids(context, &relation)?;
        let view = StoredView {
            security: super::registration::declare_view_security(
                context,
                owner.identity(),
                &relation,
                &output_columns,
                None,
            )?,
            definition: uqa_sql::catalog::stored_view::StoredViewDefinition {
                object_id: context.catalog.allocate_identity().map_err(|error| {
                    SQLError::Internal(format!(
                        "allocate materialized view `{name}` identity: {error}"
                    ))
                })?,
                query: plan,
                output_columns: Some(output_columns),
                persistence,
                options: options.to_vec(),
                kind: StoredViewKind::Materialized,
                materialized_rows,
                materialized_column_types,
                materialized_column_collations,
                populated: !with_no_data,
                catalog_oids: Some(catalog_oids),
                row_type_array_name: Some(crate::schema::types::arrays::reserve_array_name(
                    &context.namespace,
                    &relation.schema,
                    &relation.name,
                )?),
            },
        };
        publication::publish_materialized_view(
            context.publication,
            context.changes,
            relation,
            view,
            &name,
        )?;
        Ok((!with_no_data).then_some(affected_rows))
    }))
}

fn bind_refresh_target(
    context: &ViewCreationContext<'_>,
    name: &str,
) -> Result<(String, RelationIdentity, StoredView), SQLError> {
    let binding = bind_relation(
        context.locks,
        RelationLockMode::AccessExclusive,
        false,
        || {
            let (canonical, kind) = context
                .names
                .resolve_relation_kind(name)?
                .into_found()
                .ok_or_else(|| SQLError::Routine {
                    sqlstate: "42P01".into(),
                    message: format!("relation \"{name}\" does not exist"),
                })?;
            let relation =
                RelationIdentity::from_legacy_name(&canonical).map_err(SQLError::Internal)?;
            let (object_id, view) = match kind {
                RelationKind::Table => (context.catalog.relation_object_id(&canonical)?, None),
                RelationKind::MaterializedView => {
                    let view = context.views.view(&relation).ok_or_else(|| {
                        SQLError::Internal(format!("materialized view `{canonical}` disappeared"))
                    })?;
                    (Some(view.object_id), Some(view))
                }
                _ => {
                    return Err(SQLError::Routine {
                        sqlstate: "42809".into(),
                        message: format!(
                            "\"{}\" is not a table or materialized view",
                            relation.name
                        ),
                    })
                }
            };
            Ok(Some(RelationBinding {
                name: canonical,
                object_id,
                value: (relation, view),
            }))
        },
        |binding| match &binding.value.1 {
            Some(view) => context.access.ensure_maintenance(&binding.name, view),
            None => context.access.check_table_maintenance(&binding.value.0),
        },
    )?
    .ok_or_else(|| SQLError::Internal("materialized view binding disappeared".into()))?;
    let (relation, view) = binding.value;
    let view = view.ok_or_else(|| SQLError::Routine {
        sqlstate: "0A000".into(),
        message: format!("\"{}\" is not a materialized view", relation.name),
    })?;
    Ok((binding.name, relation, view))
}

pub fn refresh_materialized_view(
    transactions: &dyn ViewCreationTransactions,
    name: &str,
    concurrently: bool,
    with_no_data: bool,
) -> Result<(), SQLError> {
    if concurrently {
        return Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: "REFRESH MATERIALIZED VIEW CONCURRENTLY requires a qualifying unique index, which is not available".into(),
            });
    }
    transactions.with_view_creation(Box::new(move |context| {
        let (canonical, relation, mut view) = bind_refresh_target(context, name)?;
        if with_no_data {
            replace_materialized_rows(&mut view, None)?;
        } else {
            context.bindings.lock_relations(&view.query)?;
            let owner = view
                .security
                .owner_reference(&context.namespace.roles.role_definitions())?;
            // The stored query runs as it was created; its set-returning calls are not placed again.
            let result = {
                let _stored = SetPlacementScope::stored_definition();
                context.query_owners.with_owner(
                    &owner,
                    Box::new(|queries| queries.execute(&view.query, &[], None)),
                )
            }?;
            replace_materialized_rows(&mut view, Some(&result))?;
        }
        context.locks.prepare_definition_write()?;
        publication::publish_materialized_view(
            context.publication,
            context.changes,
            relation,
            view,
            &canonical,
        )?;
        Ok(())
    }))
}

#[cfg(test)]
mod tests;
