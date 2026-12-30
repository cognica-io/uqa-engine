//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation-lock discovery borrows lexical and stored query owners and admits only selected metadata.

use super::targets::lock_table_function_relations;
use super::RowLockContext;
use crate::row_locks::binding::{bind_relation, lock_descendants_with_control, RelationBinding};
use crate::row_locks::RelationLockMode;
use uqa_core::memory::{MemoryReservation, ProductionControl};
use uqa_sql::catalog::resolution::RelationKind;
use uqa_sql::{
    binding::{
        production::BindingNameSet,
        view_dependencies::{visit_relation_lock_inputs, RelationInput},
    },
    catalog::resolution::RelationResolution,
    plan::{CommandPlan, PlanRef, QueryPlan, UnifiedPlan},
    SQLError,
};

type BoundRelation = RelationBinding<(RelationKind, Option<MemoryReservation>)>;

fn resolve_binding<S: Clone + Send + Sync + 'static>(
    context: RowLockContext<'_, S>,
    name: &str,
    bound: bool,
    control: &ProductionControl<'_>,
) -> Result<Option<BoundRelation>, SQLError> {
    let resolution = context
        .catalog
        .resolve_relation_with_control(name, bound, control)?;
    let RelationResolution::Found(canonical, _) = &*resolution else {
        return Ok(None);
    };
    let object_id = context
        .catalog
        .relation_object_id_with_control(canonical, control)?;
    let (resolution, memory) = resolution.into_parts();
    let RelationResolution::Found(name, kind) = resolution else {
        unreachable!()
    };
    Ok(Some(RelationBinding {
        name,
        object_id,
        value: (kind, memory),
    }))
}

/// Acquire `PostgreSQL` `AccessShareLock` equivalents for every concrete table referenced by a query. The locks are transaction-scoped, so a cursor declaration keeps its bound relations alive until commit while ordinary persistent statements keep DDL from changing a source during execution.
pub fn lock_query_relations<S: Clone + Send + Sync + 'static>(
    context: RowLockContext<'_, S>,
    query: &QueryPlan,
) -> Result<(), SQLError> {
    lock_statement_relations(context, PlanRef::Query(query))
}

/// Hold the explained statement's relation identities before collecting physical metadata or executing ANALYZE.
pub fn lock_explained_relations<S: Clone + Send + Sync + 'static>(
    context: RowLockContext<'_, S>,
    plan: &UnifiedPlan,
) -> Result<(), SQLError> {
    let mut plan = PlanRef::from(plan);
    while let PlanRef::Command(command) = plan {
        plan = match command {
            CommandPlan::Explain { body, .. } => body.as_ref().into(),
            CommandPlan::CreateTableAs { query, .. }
            | CommandPlan::CreateMaterializedView { query, .. }
            | CommandPlan::DeclareCursor { query, .. } => PlanRef::Query(query),
            _ => break,
        };
    }
    lock_statement_relations(context, plan)
}

fn lock_statement_relations<S: Clone + Send + Sync + 'static>(
    context: RowLockContext<'_, S>,
    plan: PlanRef<'_>,
) -> Result<(), SQLError> {
    let resources = context.scopes.production_resources()?;
    let control = resources.control();
    control.check()?;
    let transitions = context
        .scopes
        .transition_relation_names_with_control(&control)?;
    lock_plan_relations(
        context,
        plan,
        &transitions,
        &mut BindingNameSet::new(),
        &mut BindingNameSet::new(),
        &control,
    )
}

fn lock_plan_relations<S: Clone + Send + Sync + 'static>(
    context: RowLockContext<'_, S>,
    plan: PlanRef<'_>,
    transitions: &BindingNameSet,
    locked: &mut BindingNameSet,
    visiting_views: &mut BindingNameSet,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    visit_relation_lock_inputs(
        plan,
        transitions,
        control,
        &mut |input, authority| match input {
            RelationInput::OperatorJoin(relations) => {
                lock_table_function_relations(context, relations, authority.bound, locked, control)
            }
            RelationInput::Table {
                name,
                include_descendants,
            } if authority.is_target => {
                let mode = RelationLockMode::RowExclusive;
                if let Some(binding) = bind_relation(
                    context.session,
                    mode,
                    false,
                    || resolve_binding(context, name, authority.bound, control),
                    |_| Ok(()),
                )? {
                    if binding.value.0 == RelationKind::Table {
                        lock_hierarchy(context, &binding.name, include_descendants, mode, control)?;
                    }
                }
                Ok(())
            }
            RelationInput::Table {
                name,
                include_descendants,
            } => lock_named_query_relation(
                context,
                name,
                authority.bound,
                include_descendants,
                locked,
                visiting_views,
                control,
            ),
        },
    )
}

fn lock_hierarchy<S: Clone + Send + Sync + 'static>(
    context: RowLockContext<'_, S>,
    canonical: &str,
    include_descendants: bool,
    mode: RelationLockMode,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let names = context.catalog.hierarchy_scan_tables_with_control(
        canonical,
        include_descendants,
        control,
    )?;
    lock_descendants_with_control(
        context.catalog,
        context.session,
        names
            .iter()
            .map(String::as_str)
            .filter(|name| *name != canonical),
        mode,
        false,
        control,
    )
}

fn lock_named_query_relation<S: Clone + Send + Sync + 'static>(
    context: RowLockContext<'_, S>,
    name: &str,
    relations_bound: bool,
    include_descendants: bool,
    locked: &mut BindingNameSet,
    visiting_views: &mut BindingNameSet,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let Some(binding) = bind_relation(
        context.session,
        RelationLockMode::AccessShare,
        false,
        || resolve_binding(context, name, relations_bound, control),
        |_| Ok(()),
    )?
    else {
        return Ok(());
    };
    let canonical = &binding.name;
    locked.insert_with_control(canonical, control)?;
    if let Some(relation) = uqa_sql::catalog::SystemRelation::from_qualified_name(canonical) {
        for source in relation.view_sources() {
            lock_named_query_relation(
                context,
                &control.format(format_args!("{}.{}", source.namespace(), source.name()))?,
                true,
                false,
                locked,
                visiting_views,
                control,
            )?;
        }
        return Ok(());
    }
    match binding.value.0 {
        RelationKind::Table => lock_hierarchy(
            context,
            canonical,
            include_descendants,
            RelationLockMode::AccessShare,
            control,
        ),
        RelationKind::View => {
            let found =
                context
                    .catalog
                    .with_view_plan_with_control(canonical, control, &mut |view| {
                        if !visiting_views.insert_with_control(canonical, control)? {
                            return Err(SQLError::Internal(
                                control
                                    .format(format_args!(
                                        "view `{canonical}` has a recursive relation dependency"
                                    ))?
                                    .into_parts()
                                    .0,
                            ));
                        }
                        let result = lock_plan_relations(
                            context,
                            PlanRef::Query(view),
                            &BindingNameSet::new(),
                            locked,
                            visiting_views,
                            control,
                        );
                        visiting_views.remove(canonical);
                        result
                    })?;
            if found {
                Ok(())
            } else {
                Err(SQLError::Internal(
                    control
                        .format(format_args!(
                            "resolved query view `{canonical}` disappeared before locking"
                        ))?
                        .into_parts()
                        .0,
                ))
            }
        }
        _ => Ok(()),
    }
}
