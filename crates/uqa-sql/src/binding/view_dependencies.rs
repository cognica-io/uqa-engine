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
mod targets;
pub use application_calls::ApplicationFunctionKind;
pub(crate) use owned::bind_query_relation_targets_owned;
pub use references::{
    query_plan_references_relation, source_plan_references_relation, visit_relation_lock_inputs,
    visit_row_security_relations, visit_stored_plan_function_bindings,
    visit_stored_plan_output_types, visit_stored_plan_relation_references,
    visit_stored_plan_relation_references_with_work, visit_stored_runtime_calls,
    visit_stored_runtime_calls_from, RelationAuthority, RelationInput, StoredFunctionSite,
};
pub(crate) use references::{
    visit_expression_plan_runtime_calls, visit_plan_type_metadata, visit_statement_runtime_calls,
    visit_table_function_calls_with_work, StoredPlanOutput, StoredTableFunctionObserver,
    TypeObserver,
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
    plan.try_rewrite_scalar_expressions(&mut |expression| {
        if let Some(reference) = sequence_function_reference_mut(expression) {
            *reference = resolve(reference)?;
        }
        Ok(())
    })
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
    targets::bind(targets::Root::Query(plan), inherited_ctes, resolve)
}

pub fn bind_relational_plan_relations<E>(
    plan: &mut RelationalPlan,
    visible_ctes: &std::collections::BTreeSet<String>,
    resolve: &mut impl FnMut(&str) -> Result<String, E>,
) -> Result<(), E> {
    targets::bind(
        targets::Root::Relational(plan),
        visible_ctes,
        &mut |name, _| resolve(name),
    )
}

pub fn bind_source_plan_relations<E>(
    source: &mut SourcePlan,
    visible_ctes: &std::collections::BTreeSet<String>,
    resolve: &mut impl FnMut(&str) -> Result<String, E>,
) -> Result<(), E> {
    targets::bind(
        targets::Root::Source(source),
        visible_ctes,
        &mut |name, _| resolve(name),
    )
}

pub fn relation_reference_matches(reference: &str, target: &RelationIdentity) -> bool {
    use uqa_core::RelationName;
    // A malformed stored name cannot rule out a dependency.
    RelationIdentity::borrowed_reference(reference).is_none_or(|reference| {
        reference.name == RelationName::decoded(&target.name)
            && reference
                .schema
                .is_none_or(|schema| schema == RelationName::decoded(&target.schema))
    })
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
            rename(&mut name.edit(), binding);
        }
    });
    plan.visit_sources_mut(&mut |source| match source {
        SourcePlan::Function { name, binding, .. } => rename(&mut name.edit(), binding),
        SourcePlan::FunctionGroup { functions, .. } => {
            for function in functions {
                rename(&mut function.name.edit(), &mut function.binding);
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
    targets::bind(targets::Root::Body(body), inherited, &mut |name, _| {
        resolve(name)
    })
}

pub mod restoration;
