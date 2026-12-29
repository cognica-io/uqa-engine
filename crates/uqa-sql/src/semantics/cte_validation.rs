//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` statement ownership rules for data-modifying WITH definitions.

use super::rules::RuleCatalog;
use crate::ir::observation::Decision;
use crate::plan::{CTEPlan, CTEPlanBody, CommandPlan, PlanRef, SourceTree, UnifiedPlan};
use crate::SQLError;

pub struct CTEValidationContext<'a> {
    pub catalog: &'a dyn RuleCatalog,
}

pub fn validate_plan(
    context: &CTEValidationContext<'_>,
    mut plan: &UnifiedPlan,
) -> Result<(), SQLError> {
    // EXPLAIN and PREPARE pass statement ownership to their body. A utility
    // that owns a query applies its own restriction after checking that query.
    let (root, restriction) = loop {
        match plan {
            UnifiedPlan::Query(query) => break (PlanRef::Query(query), None),
            UnifiedPlan::Command(command) => match command.as_ref() {
                CommandPlan::Explain { body, .. } | CommandPlan::Prepare { body, .. } => {
                    plan = body;
                }
                CommandPlan::CreateView { query, .. } => {
                    break (
                        PlanRef::Query(query),
                        Some("views must not contain data-modifying statements in WITH"),
                    )
                }
                CommandPlan::CreateMaterializedView { query, .. } => {
                    break (
                        PlanRef::Query(query),
                        Some("materialized views must not use data-modifying statements in WITH"),
                    )
                }
                CommandPlan::DeclareCursor { query, .. } => {
                    break (
                        PlanRef::Query(query),
                        Some("DECLARE CURSOR must not contain data-modifying statements in WITH"),
                    )
                }
                CommandPlan::CreateTableAs { query, .. } => break (PlanRef::Query(query), None),
                _ => break (PlanRef::Command(command), None),
            },
        }
    };
    let root = SourceTree::from(root);
    let ctes = root.ctes();
    // Only the statement's own WITH may contain a mutation. Its body must
    // pass the nested checks before rule lookup, in declaration order.
    for cte in ctes {
        if cte.recursive
            && cte.body.modifies_data()
            && crate::semantics::cte_references_own_name(cte)
        {
            return Err(SQLError::Routine {
                sqlstate: "42P19".into(),
                message: format!(
                    "recursive query \"{}\" must not contain data-modifying statements",
                    cte.name
                ),
            });
        }
        SourceTree::from(PlanRef::from(&cte.body)).try_visit(&mut validate_nested)?;
        if let CTEPlanBody::Command(command) = &cte.body {
            validate_command_rules(context, command)?;
        }
    }
    root.try_visit_body_inputs(&mut validate_nested)?;
    if let Some(message) = restriction {
        if contains_command(ctes) {
            return Err(SQLError::Unsupported(message.into()));
        }
    }
    Ok(())
}

fn contains_command(ctes: &[CTEPlan]) -> bool {
    ctes.iter().any(|cte| cte.body.modifies_data())
}

fn validate_nested(tree: SourceTree<'_>) -> Result<Decision, SQLError> {
    if contains_command(tree.ctes()) {
        return Err(SQLError::Unsupported(
            "WITH clause containing a data-modifying statement must be at the top level".into(),
        ));
    }
    Ok(Decision::Descend)
}

fn validate_command_rules(
    context: &CTEValidationContext<'_>,
    command: &CommandPlan,
) -> Result<(), SQLError> {
    use crate::ast::RuleEvent;
    let (table, bound, event) = match command {
        CommandPlan::Insert(plan) => (
            plan.table.as_str(),
            plan.target_relation_bound,
            RuleEvent::Insert,
        ),
        CommandPlan::Update(plan) => (
            plan.table.as_str(),
            plan.target_relation_bound,
            RuleEvent::Update,
        ),
        CommandPlan::Delete(plan) => (
            plan.table.as_str(),
            plan.target_relation_bound,
            RuleEvent::Delete,
        ),
        _ => return Ok(()),
    };
    let table = context.catalog.resolve_mutation_target(table, bound)?;
    if crate::catalog::VirtualRelation::from_qualified_name(&table).is_some() {
        // Virtual catalog relations have no entries in the stored rewrite-rule registry.
        return Ok(());
    }
    let rules = context.catalog.capture_rules(&table, event)?;
    if rules.is_empty()? {
        return Ok(());
    }
    super::rules::validate_rule_returning_contract(
        context.catalog,
        &table,
        event,
        command
            .returning()
            .is_some_and(|returning| !returning.is_empty()),
    )?;
    for rule in rules.iter() {
        let rule = &rule?.definition;
        let kind = if !rule.instead && !rule.actions.is_empty() {
            Some("DO ALSO")
        } else if rule.instead && rule.condition.is_some() {
            Some("conditional DO INSTEAD")
        } else if rule.instead && rule.actions.is_empty() {
            Some("DO INSTEAD NOTHING")
        } else if rule.instead && rule.actions.len() > 1 {
            Some("multi-statement DO INSTEAD")
        } else {
            None
        };
        if let Some(kind) = kind {
            return Err(SQLError::Unsupported(format!(
                "{kind} rules are not supported for data-modifying statements in WITH"
            )));
        }
    }
    Ok(())
}
