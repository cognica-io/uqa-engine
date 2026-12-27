//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Regular-view creation, source binding, and replacement publication.
use super::{
    context::{ViewCreationContext, ViewCreationTransactions},
    publication, ViewRegistration,
};
use crate::catalog::view::{StoredView, StoredViewKind};
use crate::row_locks::{
    binding::{bind_relation, RelationBinding},
    RelationLockMode,
};
use uqa_core::RelationIdentity;
use uqa_sql::{
    catalog::{
        regrole_dependencies::StoredRegroleConstants,
        stored_view::ViewDefinitions,
        view::{create_view_output_columns, named_view_schema, validate_view_column_types},
    },
    plan::QueryPlan,
    schema::view_creation::{
        replacement_is_view, temporary_view_notice, validate_replacement_schema,
        view_becomes_temporary, view_creation_target,
    },
    SQLError,
};

pub(super) fn declare_view_security(
    context: &ViewCreationContext<'_>,
    owner: uqa_sql::catalog::roles::RoleIdentity,
    relation: &RelationIdentity,
    columns: &[String],
    existing: Option<&uqa_sql::catalog::security::BoundTableSecurity>,
) -> Result<uqa_sql::catalog::security::BoundTableSecurity, SQLError> {
    context
        .namespace
        .declare_table_security(
            owner,
            &relation.schema,
            columns.iter().map(String::as_str),
            existing,
        )
        .map_err(|error| crate::storage_errors::storage_error("create view catalog tuples", &error))
}

pub fn register_view(
    transactions: &dyn ViewCreationTransactions,
    name: &str,
    body: uqa_sql::ast::SelectStmt,
) -> Result<(), SQLError> {
    transactions.with_view_creation(Box::new(move |context| {
        let plan = QueryPlan::lower_with(body, &|aggregate: &str| {
            context
                .routines
                .has_registered_aggregate_function(aggregate)
        });
        register_view_plan_inner(
            context,
            ViewRegistration {
                name,
                column_names: &[],
                plan,
                or_replace: true,
                persistence: uqa_sql::ast::RelationPersistence::Permanent,
                options: &[],
                params: &[],
            },
        )
    }))
}
pub fn register_view_plan(
    transactions: &dyn ViewCreationTransactions,
    registration: ViewRegistration<'_>,
) -> Result<(), SQLError> {
    transactions.with_view_creation(Box::new(move |context| {
        register_view_plan_inner(context, registration)
    }))
}

/// Each lock attempt selects an immutable registry generation. Release the
/// read guard before waiting and keep the validated query and ACL together.
fn replacement_snapshot(
    context: &ViewCreationContext<'_>,
    name: &str,
    relation: &RelationIdentity,
    or_replace: bool,
    replacement_schema: &uqa_sql::RowSchema,
) -> Result<Option<ViewDefinitions>, SQLError> {
    let binding = bind_relation(
        context.locks,
        RelationLockMode::AccessExclusive,
        false,
        || {
            let kind = context.names.relation_kind_at(name).map_err(|error| {
                SQLError::Internal(format!("resolve relation `{name}`: {error}"))
            })?;
            if !replacement_is_view(name, kind, or_replace)? {
                return Ok(None);
            }
            let views = (**context.publication.views_read()).clone();
            let view = views.get(relation).ok_or_else(|| {
                SQLError::Internal(format!(
                    "view `{name}` exists in the catalog but has no loaded definition"
                ))
            })?;
            Ok(Some(RelationBinding {
                name: name.into(),
                object_id: Some(view.object_id),
                value: views,
            }))
        },
        |binding| {
            context
                .owners
                .ensure_owner(name, &binding.value[relation])?;
            context.namespace.ensure_create(name)
        },
    )?;
    if let Some(binding) = &binding {
        let existing = &binding.value[relation];
        if let Some(script) = context.namespace.runtime.script_objects() {
            script.replace(uqa_sql::catalog::dependencies::ObjectAddress::whole(
                uqa_sql::catalog::dependencies::RELATION_CLASS,
                existing.relation_oids().relation,
            ))?;
        }
        let existing_schema = uqa_sql::semantics::view_rewrite::context::stored_view_schema(
            context.rewrite,
            existing.rewrite_definition_ref(),
        )?;
        validate_replacement_schema(&existing_schema, replacement_schema)?;
    }
    Ok(binding.map(|binding| binding.value))
}

pub(super) fn reject_regrole_constants(
    context: &ViewCreationContext<'_>,
    plan: &mut QueryPlan,
) -> Result<(), SQLError> {
    let mut constants = StoredRegroleConstants::default();
    constants.collect_query_plan(plan);
    constants.reject_with(context.regroles)
}
fn register_view_plan_inner(
    context: &ViewCreationContext<'_>,
    registration: ViewRegistration<'_>,
) -> Result<(), SQLError> {
    let ViewRegistration {
        name,
        column_names,
        mut plan,
        or_replace,
        persistence,
        options,
        params,
    } = registration;
    context
        .catalog
        .synchronize()
        .map_err(|err| SQLError::Internal(format!("refresh view catalog: {err}")))?;
    let owner = context.namespace.bind_owner()?;
    context.bindings.lock_relations(&plan)?;
    let uses_temporary_relation = context.bindings.bind_relations(&mut plan)?;
    if view_becomes_temporary(persistence, uses_temporary_relation) {
        context.notices.push(temporary_view_notice(name)?);
    }
    let (name, persistence) = view_creation_target(
        &context.namespace,
        name,
        persistence,
        uses_temporary_relation,
    )?;
    let relation = RelationIdentity::from_legacy_name(&name)
        .map_err(|err| SQLError::Internal(format!("invalid canonical view name: {err}")))?;
    let query_schema = context.bindings.bind_routines(&mut plan, params)?;
    context.bindings.bind_type_identities(&mut plan)?;
    uqa_sql::schema::dependencies::oid_alias::read_oid_alias_constants_in_plan(
        context.aliases,
        &mut plan,
    )?;
    reject_regrole_constants(context, &mut plan)?;
    let output_columns = create_view_output_columns(&query_schema, column_names)?;
    // DefineVirtualRelation describes every column with BuildDescForRelation, a replaced view as well, which requires USAGE on its type before CheckAttributeNamesTypes rejects a pseudo-type.
    for ty in query_schema.column_types().iter().flatten() {
        context.routines.require_type_usage(ty)?;
    }
    validate_view_column_types(&query_schema, &output_columns)?;
    let replacement_schema = named_view_schema(&query_schema, &output_columns)?;
    let snapshot =
        replacement_snapshot(context, &name, &relation, or_replace, &replacement_schema)?;
    let existing_view = snapshot.as_ref().map(|views| &views[&relation]);
    if existing_view.is_none() {
        context.namespace.retain_owner(&owner)?;
    }
    context.locks.prepare_definition_write()?;
    context.namespace.ensure_create(&name)?;
    // A replaced view keeps its identity and OIDs.
    let (object_id, catalog_oids) = if let Some(existing) = existing_view {
        (existing.object_id, existing.catalog_oids)
    } else {
        let object_id = context.catalog.allocate_identity().map_err(|error| {
            SQLError::Internal(format!("allocate view `{name}` identity: {error}"))
        })?;
        (object_id, Some(allocate_view_oids(context, &relation)?))
    };
    let row_type_array_name = existing_view.and_then(|view| view.row_type_array_name.clone());
    let mut view = StoredView {
        security: declare_view_security(
            context,
            owner.identity(),
            &relation,
            &output_columns,
            existing_view.map(|view| &view.security),
        )?,
        definition: uqa_sql::catalog::stored_view::StoredViewDefinition {
            object_id,
            query: plan,
            output_columns: Some(output_columns),
            persistence,
            options: options.to_vec(),
            kind: StoredViewKind::View,
            materialized_rows: Vec::new(),
            materialized_column_types: Vec::new(),
            materialized_column_collations: None,
            populated: true,
            catalog_oids,
            row_type_array_name,
        },
    };
    uqa_sql::semantics::view_rewrite::validate_view_definition_check_option(
        context.rewrite,
        &name,
        view.rewrite_definition_ref(),
    )?;
    if existing_view.is_none() {
        context.namespace.reserve_row_type_name(&name)?;
        view.row_type_array_name = Some(crate::schema::types::arrays::reserve_array_name(
            &context.namespace,
            &relation.schema,
            &relation.name,
        )?);
    }
    publication::publish_regular_view(context.publication, context.changes, relation, view, &name)?;
    Ok(())
}

/// The OIDs of a new view or materialized view: its relation, array type and row type, then its `_RETURN` rule.
pub(super) fn allocate_view_oids(
    context: &ViewCreationContext<'_>,
    relation: &RelationIdentity,
) -> Result<uqa_sql::catalog::relation_oids::RelationCatalogOids, SQLError> {
    context
        .identities
        .allocator(crate::catalog::identity::allocate_catalog_object_id)
        .allocate_relation_oids(
            uqa_sql::catalog::relation_oids::RelationOidKind::View,
            relation,
        )
}
