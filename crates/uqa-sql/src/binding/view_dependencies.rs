//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored-view relation and sequence binding/dependency analysis.

use crate::ast::FunctionBinding;
use crate::{
    plan::{QueryPlan, RelationalPlan, SourcePlan},
    ScalarExpr,
};
use uqa_core::{RelationIdentity, Value};

mod application_calls;
pub(crate) mod owned;
mod references;
mod stored_query;
pub use application_calls::ApplicationFunctionKind;
pub(crate) use owned::bind_query_relation_targets_owned;
pub(crate) use references::{
    visit_expression_plan_runtime_calls, visit_plan_type_metadata, visit_statement_runtime_calls,
    visit_table_function_calls_with_work, StoredPlanOutput, StoredTableFunctionObserver,
    TypeObserver,
};
pub use references::{
    visit_row_security_relations, visit_stored_plan_function_bindings,
    visit_stored_plan_output_types, visit_stored_plan_relation_references,
    visit_stored_plan_relation_references_with_work, visit_stored_runtime_calls,
    visit_stored_runtime_calls_from, RelationAuthority, StoredFunctionSite,
};
pub use stored_query::visit_stored_query_json_runtime_calls;
pub(crate) use stored_query::{read_stored_query, visit_expression_plan_json_runtime_calls};

pub fn canonical_virtual_relation_reference(reference: &str) -> Option<String> {
    crate::catalog::resolve_virtual_relation(&[], reference)
        .map(crate::catalog::VirtualRelation::qualified_name)
}

pub fn sequence_function_reference_mut(expression: &mut ScalarExpr) -> Option<&mut String> {
    let ScalarExpr::Func {
        name,
        binding,
        args,
        ..
    } = expression
    else {
        return None;
    };
    if !crate::catalog::builtin_routines::SequenceFunction::references_sequence(
        name,
        binding.as_ref(),
    ) {
        return None;
    }
    regclass_literal_mut(args.first_mut()?)
}

pub fn sequence_function_reference(expression: &ScalarExpr) -> Option<&str> {
    let ScalarExpr::Func {
        name,
        binding,
        args,
        ..
    } = expression
    else {
        return None;
    };
    if !crate::catalog::builtin_routines::SequenceFunction::references_sequence(
        name,
        binding.as_ref(),
    ) {
        return None;
    }
    let mut expression = args.first()?;
    loop {
        match expression {
            ScalarExpr::Literal(Value::Str(reference)) => return Some(reference),
            ScalarExpr::Cast { expr, ty, .. } if is_regclass_cast(ty) => expression = expr,
            _ => return None,
        }
    }
}

pub(crate) fn is_regclass_cast(ty: &str) -> bool {
    crate::ColumnType::from_sql_name(ty).is_ok_and(|ty| matches!(ty, crate::ColumnType::Regclass))
}

pub fn regclass_literal_mut(mut expression: &mut ScalarExpr) -> Option<&mut String> {
    loop {
        match expression {
            ScalarExpr::Literal(Value::Str(reference)) => return Some(reference),
            ScalarExpr::Cast { expr, ty, .. } if is_regclass_cast(ty) => expression = expr,
            _ => return None,
        }
    }
}

pub fn bind_query_plan_sequence_references<E>(
    plan: &mut QueryPlan,
    resolve: &mut impl FnMut(&str) -> Result<String, E>,
) -> Result<(), E> {
    let mut error = None;
    plan.rewrite_scalar_expressions(&mut |expression| {
        if error.is_some() {
            return;
        }
        let Some(reference) = sequence_function_reference_mut(expression) else {
            return;
        };
        match resolve(reference) {
            Ok(canonical) => *reference = canonical,
            Err(binding_error) => error = Some(binding_error),
        }
    });
    error.map_or(Ok(()), Err)
}

pub fn bind_query_plan_relations<E>(
    plan: &mut QueryPlan,
    inherited_ctes: &std::collections::BTreeSet<String>,
    resolve: &mut impl FnMut(&str) -> Result<String, E>,
) -> Result<(), E> {
    bind_query_plan_relation_targets(plan, inherited_ctes, &mut |name, _| resolve(name))
}

/// Bind concrete relation references with their inheritance scope, excluding CTE aliases at every query boundary.
pub fn bind_query_plan_relation_targets<E>(
    plan: &mut QueryPlan,
    inherited_ctes: &std::collections::BTreeSet<String>,
    resolve: &mut impl FnMut(&str, bool) -> Result<String, E>,
) -> Result<(), E> {
    // Non-recursive CTEs see outer and preceding CTEs. WITH RECURSIVE makes every sibling visible while each body is bound, after which execution orders dependencies before their consumers.
    let mut visible_ctes = inherited_ctes.clone();
    let recursive_ctes = plan.ctes.iter().any(|cte| cte.recursive).then(|| {
        plan.ctes
            .iter()
            .map(|cte| cte.name.clone())
            .collect::<std::collections::BTreeSet<_>>()
    });
    for cte in &mut plan.ctes {
        let body_ctes = recursive_ctes.as_ref().map_or_else(
            || visible_ctes.clone(),
            |ctes| inherited_ctes.union(ctes).cloned().collect(),
        );
        bind_cte_relation_targets(&mut cte.body, &body_ctes, resolve)?;
        visible_ctes.insert(cte.name.clone());
    }
    bind_relational_targets(&mut plan.root, &visible_ctes, resolve)?;
    plan.relations_bound = true;
    Ok(())
}

pub fn bind_relational_plan_relations<E>(
    plan: &mut RelationalPlan,
    visible_ctes: &std::collections::BTreeSet<String>,
    resolve: &mut impl FnMut(&str) -> Result<String, E>,
) -> Result<(), E> {
    bind_relational_targets(plan, visible_ctes, &mut |name, _| resolve(name))
}

fn bind_relational_targets<E>(
    plan: &mut RelationalPlan,
    visible_ctes: &std::collections::BTreeSet<String>,
    resolve: &mut impl FnMut(&str, bool) -> Result<String, E>,
) -> Result<(), E> {
    match plan {
        RelationalPlan::QueryBlock(block) => {
            if let Some(source) = &mut block.from {
                bind_source_targets(source, visible_ctes, resolve)?;
            }
            for subquery in &mut block.subqueries {
                bind_query_plan_relation_targets(subquery, visible_ctes, resolve)?;
            }
        }
        RelationalPlan::SetOp {
            left,
            right,
            subqueries,
            ..
        } => {
            bind_query_plan_relation_targets(left, visible_ctes, resolve)?;
            bind_query_plan_relation_targets(right, visible_ctes, resolve)?;
            for subquery in subqueries {
                bind_query_plan_relation_targets(subquery, visible_ctes, resolve)?;
            }
        }
        RelationalPlan::Values { subqueries, .. } => {
            for subquery in subqueries {
                bind_query_plan_relation_targets(subquery, visible_ctes, resolve)?;
            }
        }
    }
    Ok(())
}

pub fn bind_source_plan_relations<E>(
    source: &mut SourcePlan,
    visible_ctes: &std::collections::BTreeSet<String>,
    resolve: &mut impl FnMut(&str) -> Result<String, E>,
) -> Result<(), E> {
    bind_source_targets(source, visible_ctes, &mut |name, _| resolve(name))
}

fn bind_source_targets<E>(
    source: &mut SourcePlan,
    visible_ctes: &std::collections::BTreeSet<String>,
    resolve: &mut impl FnMut(&str, bool) -> Result<String, E>,
) -> Result<(), E> {
    match source {
        crate::plan::SourcePlan::RetainedRows(_) => {}
        SourcePlan::Table {
            name,
            qualifier,
            include_descendants,
            ..
        } => {
            if qualifier.is_empty() {
                **qualifier = RelationIdentity::parse_reference(name)
                    .map_or_else(|_| name.clone(), |(_, relation)| relation);
            }
            let is_cte = RelationIdentity::parse_reference(name).is_ok_and(|(schema, relation)| {
                schema.is_none() && visible_ctes.contains(&relation)
            });
            if !is_cte {
                *name = resolve(name, *include_descendants)?;
            }
        }
        SourcePlan::Join { left, right, .. } => {
            bind_source_targets(left, visible_ctes, resolve)?;
            bind_source_targets(right, visible_ctes, resolve)?;
        }
        SourcePlan::Subquery { body, .. } => {
            bind_query_plan_relation_targets(body, visible_ctes, resolve)?;
        }
        SourcePlan::Function {
            name,
            output_name,
            relations,
            ..
        } => {
            if output_name.is_empty() {
                *output_name = RelationIdentity::parse_reference(name)
                    .map_or_else(|_| name.clone(), |(_, function)| function);
            }
            if let Some(relations) = relations {
                relations.left = resolve(&relations.left, false)?;
                relations.right = resolve(&relations.right, false)?;
            }
        }
        SourcePlan::FunctionGroup { functions, .. } => {
            for function in functions {
                if function.output_name.is_empty() {
                    function.output_name = RelationIdentity::parse_reference(&function.name)
                        .map_or_else(|_| function.name.clone(), |(_, name)| name);
                }
                if let Some(relations) = &mut function.relations {
                    relations.left = resolve(&relations.left, false)?;
                    relations.right = resolve(&relations.right, false)?;
                }
            }
        }
        SourcePlan::Values { .. } => {}
    }
    Ok(())
}

pub fn relation_reference_matches(reference: &str, target: &RelationIdentity) -> bool {
    match RelationIdentity::parse_reference(reference) {
        Ok((Some(schema), name)) => schema == target.schema && name == target.name,
        Ok((None, name)) => name == target.name,
        // A malformed stored plan must fail closed: treating it as unrelated
        // could permit DDL to leave an unexecutable view behind.
        Err(_) => true,
    }
}

pub fn source_plan_references_relation(
    source: &crate::plan::SourcePlan,
    target: &RelationIdentity,
    ctes: &std::collections::BTreeSet<String>,
) -> bool {
    match source {
        crate::plan::SourcePlan::RetainedRows(_) => false,
        crate::plan::SourcePlan::Table { name, .. } => {
            let is_cte = RelationIdentity::parse_reference(name)
                .is_ok_and(|(schema, relation)| schema.is_none() && ctes.contains(&relation));
            !is_cte && relation_reference_matches(name, target)
        }
        crate::plan::SourcePlan::Join { left, right, .. } => {
            source_plan_references_relation(left, target, ctes)
                || source_plan_references_relation(right, target, ctes)
        }
        crate::plan::SourcePlan::Subquery { body, .. } => {
            query_plan_references_relation(body, target, ctes)
        }
        crate::plan::SourcePlan::Function { relations, .. } => {
            relations.as_ref().is_some_and(|relations| {
                relation_reference_matches(&relations.left, target)
                    || relation_reference_matches(&relations.right, target)
            })
        }
        crate::plan::SourcePlan::FunctionGroup { functions, .. } => {
            functions.iter().any(|function| {
                function.relations.as_ref().is_some_and(|relations| {
                    relation_reference_matches(&relations.left, target)
                        || relation_reference_matches(&relations.right, target)
                })
            })
        }
        crate::plan::SourcePlan::Values { .. } => false,
    }
}

pub fn query_plan_references_relation(
    query: &crate::plan::QueryPlan,
    target: &RelationIdentity,
    inherited_ctes: &std::collections::BTreeSet<String>,
) -> bool {
    let mut ctes = inherited_ctes.clone();
    let recursive = query.ctes.iter().any(|cte| cte.recursive).then(|| {
        inherited_ctes
            .iter()
            .cloned()
            .chain(query.ctes.iter().map(|cte| cte.name.clone()))
            .collect()
    });
    for cte in &query.ctes {
        if cte_plan_references_relation(&cte.body, target, recursive.as_ref().unwrap_or(&ctes)) {
            return true;
        }
        ctes.insert(cte.name.clone());
    }
    match &query.root {
        crate::plan::RelationalPlan::QueryBlock(block) => {
            block
                .from
                .as_ref()
                .is_some_and(|source| source_plan_references_relation(source, target, &ctes))
                || block
                    .subqueries
                    .iter()
                    .any(|query| query_plan_references_relation(query, target, &ctes))
        }
        crate::plan::RelationalPlan::SetOp {
            left,
            right,
            subqueries,
            ..
        } => {
            query_plan_references_relation(left, target, &ctes)
                || query_plan_references_relation(right, target, &ctes)
                || subqueries
                    .iter()
                    .any(|query| query_plan_references_relation(query, target, &ctes))
        }
        crate::plan::RelationalPlan::Values { subqueries, .. } => subqueries
            .iter()
            .any(|query| query_plan_references_relation(query, target, &ctes)),
    }
}

pub fn query_plan_references_sequence(plan: &QueryPlan, target: &RelationIdentity) -> bool {
    let mut referenced = false;
    plan.visit_scalar_expressions(&mut |root| {
        root.visit(&mut |expression| {
            if let Some(reference) = sequence_function_reference(expression) {
                referenced |= relation_reference_matches(reference, target);
            }
        });
    });
    referenced
}

pub use crate::routines::function_binding_matches;

fn function_binding_needs_object_identity(binding: &FunctionBinding) -> bool {
    !binding.builtin
        && binding.dispatch.is_none()
        && binding.resolution_error.is_none()
        && binding.object_id.is_none()
}

/// Inspect borrowed scalar roots and table calls, stopping at the first match in either tree.
fn query_has_call(
    plan: &QueryPlan,
    mut scalar: impl FnMut(&ScalarExpr) -> bool,
    table: impl Fn(&FunctionBinding) -> bool,
) -> bool {
    use crate::{ir::observation::Decision, plan::SourceTree};
    if plan
        .try_visit_scalar_expressions(&mut |root| {
            if root.any_node(&mut scalar) {
                Err(())
            } else {
                Ok(())
            }
        })
        .is_err()
    {
        return true;
    }
    let Ok(found) = SourceTree::Query(plan).try_visit(&mut |input| {
        let matches = match input {
            SourceTree::Source(SourcePlan::Function { binding, .. }) => {
                binding.as_ref().is_some_and(&table)
            }
            SourceTree::Source(SourcePlan::FunctionGroup { functions, .. }) => functions
                .iter()
                .filter_map(|function| function.binding.as_ref())
                .any(&table),
            _ => false,
        };
        Ok::<_, std::convert::Infallible>(if matches {
            Decision::Stop
        } else {
            Decision::Descend
        })
    });
    found
}

pub fn query_plan_has_legacy_routine_identity(plan: &QueryPlan) -> bool {
    query_plan_has_legacy_routine_identity_with_types(plan, None)
}

/// Preserve unbound host callbacks when their catalog context is available during restoration.
pub fn query_plan_has_legacy_routine_identity_with_types(
    plan: &QueryPlan,
    types: Option<&dyn crate::FunctionTypeResolver>,
) -> bool {
    query_has_call(
        plan,
        |expression| {
            let ScalarExpr::Func {
                name,
                binding,
                order_syntax,
                order_by,
                ..
            } = expression
            else {
                return false;
            };
            let binding = binding.as_ref();
            binding.is_some_and(function_binding_needs_object_identity)
                || crate::type_resolution::json_path::requires_binding(name, binding, types)
                || crate::type_resolution::text_output::requires_binding(name, binding, types)
                || crate::type_resolution::concatenation::requires_binding(name, binding, types)
                // Legacy ordered-set calls need both the combined signature and the written syntax.
                || (*order_syntax == crate::ast::FunctionOrderSyntax::Legacy
                    && super::ordered_calls::uses_ordered_arguments(
                        *order_syntax, name, binding, order_by.len(),
                    ))
        },
        function_binding_needs_object_identity,
    )
}

pub fn query_plan_references_function(plan: &QueryPlan, target: &FunctionBinding) -> bool {
    let selected = |binding: &FunctionBinding| function_binding_matches(binding, target);
    query_has_call(
        plan,
        |expression| matches!(expression, ScalarExpr::Func { binding: Some(binding), .. } if selected(binding)),
        selected,
    )
}

pub fn rewrite_query_plan_routine_identity(
    plan: &mut QueryPlan,
    target: &FunctionBinding,
    new_name: &str,
) -> bool {
    let mut changed = false;
    let mut rename = |name: &mut String, binding: &mut Option<FunctionBinding>| {
        if let Some(binding) = binding
            .as_mut()
            .filter(|binding| function_binding_matches(binding, target))
        {
            new_name.clone_into(name);
            binding.name = new_name.into();
            changed = true;
        }
    };
    plan.rewrite_scalar_expressions(&mut |expression| {
        if let ScalarExpr::Func { name, binding, .. } = expression {
            rename(name, binding);
        }
    });
    plan.visit_sources_mut(&mut |source| match source {
        SourcePlan::Function { name, binding, .. } => rename(name, binding),
        SourcePlan::FunctionGroup { functions, .. } => {
            for function in functions {
                rename(&mut function.name, &mut function.binding);
            }
        }
        _ => {}
    });
    changed
}

pub fn bind_cte_plan_relations<E>(
    body: &mut crate::plan::CTEPlanBody,
    inherited: &std::collections::BTreeSet<String>,
    resolve: &mut impl FnMut(&str) -> Result<String, E>,
) -> Result<(), E> {
    bind_cte_relation_targets(body, inherited, &mut |name, _| resolve(name))
}

fn bind_cte_relation_targets<E>(
    body: &mut crate::plan::CTEPlanBody,
    inherited: &std::collections::BTreeSet<String>,
    resolve: &mut impl FnMut(&str, bool) -> Result<String, E>,
) -> Result<(), E> {
    let crate::plan::CTEPlanBody::Command(command) = body else {
        let crate::plan::CTEPlanBody::Query(query) = body else {
            unreachable!()
        };
        return bind_query_plan_relation_targets(query, inherited, resolve);
    };
    let include_descendants = match command.as_ref() {
        crate::plan::CommandPlan::Update(plan) => plan.include_descendants,
        crate::plan::CommandPlan::Delete(plan) => plan.include_descendants,
        _ => false,
    };
    if let Some(target) = command.mutation_target_mut() {
        *target = resolve(target, include_descendants)?;
    }
    command.mark_stored_cte_target_bound();
    let mut visible = inherited.clone();
    if let Some(ctes) = command.ctes_mut() {
        let recursive = ctes.iter().any(|cte| cte.recursive).then(|| {
            ctes.iter()
                .map(|cte| cte.name.clone())
                .collect::<std::collections::BTreeSet<_>>()
        });
        for cte in ctes {
            let scope = recursive.as_ref().map_or_else(
                || visible.clone(),
                |names| inherited.union(names).cloned().collect(),
            );
            bind_cte_relation_targets(&mut cte.body, &scope, resolve)?;
            visible.insert(cte.name.clone());
        }
    }
    if let Some(source) = command.source_input_mut() {
        bind_source_targets(source, &visible, resolve)?;
    }
    for query in command.query_inputs_mut() {
        bind_query_plan_relation_targets(query, &visible, resolve)?;
    }
    Ok(())
}

fn cte_plan_references_relation(
    body: &crate::plan::CTEPlanBody,
    target: &RelationIdentity,
    inherited: &std::collections::BTreeSet<String>,
) -> bool {
    match body {
        crate::plan::CTEPlanBody::Query(query) => {
            query_plan_references_relation(query, target, inherited)
        }
        crate::plan::CTEPlanBody::Command(command) => {
            let mut visible = inherited.clone();
            visible.extend(command.ctes().iter().map(|cte| cte.name.clone()));
            command
                .mutation_target()
                .is_some_and(|name| relation_reference_matches(name, target))
                || command
                    .ctes()
                    .iter()
                    .any(|cte| cte_plan_references_relation(&cte.body, target, &visible))
                || command
                    .source_input()
                    .is_some_and(|source| source_plan_references_relation(source, target, &visible))
                || command
                    .query_inputs()
                    .any(|query| query_plan_references_relation(query, target, &visible))
        }
    }
}

pub mod restoration;
