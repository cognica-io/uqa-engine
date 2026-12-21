//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Render the selected base access in all formats from one retained description.

use super::properties::{array, Object, Property};
use uqa_core::memory::{Produced, ProductionControl, ProductionString};
use uqa_sql::{
    expr::quote_ident_with_control,
    plan::{ComputePlan, RelationalPlan, UnifiedPlan},
    result::explain::{RelationScan, ScanAccess},
    SQLError,
};

/// The outer operations wrap the base access in plan order. The same
/// path feeds text indentation and structured child relationships.
pub(super) fn parents(body: &UnifiedPlan) -> impl Iterator<Item = &'static str> {
    let block = match body {
        UnifiedPlan::Query(query) => match &query.root {
            RelationalPlan::QueryBlock(block) => Some((block, super::query_node_type(query))),
            _ => None,
        },
        UnifiedPlan::Command(_) => None,
    };
    let wrappers = block.map_or([None; 3], |(block, node)| {
        let projection = matches!(block.compute, ComputePlan::Project)
            && block.group_by.is_empty()
            && block.grouping_sets.is_empty()
            && block.order_by.is_empty()
            && !block.distinct;
        [
            (block.limit.is_some() || block.offset.is_some()).then_some("Limit"),
            (!block.locking.is_empty()).then_some("LockRows"),
            (!projection).then_some(node),
        ]
    });
    wrappers.into_iter().flatten()
}

pub(super) fn text(
    scan: &RelationScan,
    verbose: bool,
    control: ProductionControl<'_>,
) -> Result<Produced<String>, SQLError> {
    let mut text = ProductionString::new(control);
    text.push_str(scan.access.label())?;
    if let ScanAccess::Index { name, .. } = &scan.access {
        text.push_str(" using ")?;
        text.push_str(&quote_ident_with_control(name, &control)?)?;
    }
    text.push_str(" on ")?;
    if verbose {
        text.push_str(&quote_ident_with_control(&scan.schema, &control)?)?;
        text.push_str(".")?;
    }
    text.push_str(&quote_ident_with_control(&scan.relation, &control)?)?;
    if scan.alias.as_str() != scan.relation.as_str() {
        text.push_str(" ")?;
        text.push_str(&quote_ident_with_control(&scan.alias, &control)?)?;
    }
    Ok(text.finish()?)
}

pub(super) fn node<'a, 'c>(
    plan: &mut Object<'a, 'c>,
    body: &UnifiedPlan,
    scan: Option<&'a RelationScan>,
    verbose: bool,
    control: ProductionControl<'c>,
) -> Result<(), SQLError> {
    let Some(scan) = scan else {
        let operator = match body {
            UnifiedPlan::Query(query) => super::query_node_type(query),
            UnifiedPlan::Command(command) => command.name(),
        };
        return plan.insert("Node Type", Property::Text(operator));
    };
    let mut parents = parents(body);
    let Some(root) = parents.next() else {
        return fields(plan, scan, verbose);
    };
    plan.insert("Node Type", Property::Text(root))?;
    children(plan, scan, verbose, &mut parents, control)
}

fn children<'a, 'c>(
    plan: &mut Object<'a, 'c>,
    scan: &'a RelationScan,
    verbose: bool,
    parents: &mut impl Iterator<Item = &'static str>,
    control: ProductionControl<'c>,
) -> Result<(), SQLError> {
    let mut child = Object::new(control);
    if let Some(parent) = parents.next() {
        child.insert("Node Type", Property::Text(parent))?;
        children(&mut child, scan, verbose, parents, control)?;
    } else {
        fields(&mut child, scan, verbose)?;
    }
    child.insert("Parent Relationship", Property::Text("Outer"))?;
    plan.insert("Plans", array(control, [child.finish()])?)
}

fn fields<'a>(
    plan: &mut Object<'a, '_>,
    scan: &'a RelationScan,
    verbose: bool,
) -> Result<(), SQLError> {
    plan.insert("Node Type", Property::Text(scan.access.label()))?;
    if let ScanAccess::Index { name, .. } = &scan.access {
        plan.insert("Index Name", Property::Text(name))?;
    }
    plan.insert("Relation Name", Property::Text(&scan.relation))?;
    if verbose {
        plan.insert("Schema", Property::Text(&scan.schema))?;
    }
    plan.insert("Alias", Property::Text(&scan.alias))?;
    if let Some(condition) = &scan.condition {
        plan.insert(scan.access.condition_label(), Property::Text(condition))?;
    }
    Ok(())
}
