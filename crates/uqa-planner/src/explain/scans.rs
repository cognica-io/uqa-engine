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

const SORT_KEY: &str = "Sort Key";

pub(super) enum Parent {
    Operation(&'static str),
    Sort,
}

impl Parent {
    fn label(&self) -> &'static str {
        match self {
            Self::Operation(name) => name,
            Self::Sort => "Sort",
        }
    }

    pub(super) fn write_text(
        &self,
        output: &mut ProductionString<'_>,
        scan: &RelationScan,
        depth: usize,
    ) -> Result<(), SQLError> {
        output.push_str(self.label())?;
        if matches!(self, Self::Sort) {
            indent(output, depth)?;
            output.push_str(SORT_KEY)?;
            output.push_str(": ")?;
            for (i, key) in scan.sort_keys.iter().enumerate() {
                if i != 0 {
                    output.push_str(", ")?;
                }
                output.push_str(key)?;
            }
        }
        Ok(())
    }

    fn fields<'a, 'c>(
        &self,
        plan: &mut Object<'a, 'c>,
        scan: &'a RelationScan,
        control: ProductionControl<'c>,
    ) -> Result<(), SQLError> {
        plan.insert("Node Type", Property::Text(self.label()))?;
        if matches!(self, Self::Sort) {
            plan.insert(
                SORT_KEY,
                array(
                    control,
                    scan.sort_keys.iter().map(|key| Ok(Property::Text(key))),
                )?,
            )?;
        }
        Ok(())
    }
}

/// The outer operations wrap the base access in plan order. The same
/// path feeds text indentation and structured child relationships.
pub(super) fn parents(body: &UnifiedPlan, scan: &RelationScan) -> impl Iterator<Item = Parent> {
    let block = match body {
        UnifiedPlan::Query(query) => match &query.root {
            RelationalPlan::QueryBlock(block) => Some((block, super::query_node_type(query))),
            _ => None,
        },
        UnifiedPlan::Command(_) => None,
    };
    let wrappers = block.map_or([None, None, None, None], |(block, node)| {
        let projection = matches!(block.compute, ComputePlan::Project)
            && block.group_by.is_empty()
            && block.grouping_sets.is_empty()
            && (block.order_by.is_empty()
                || !scan.sort_keys.is_empty()
                || matches!(scan.access, ScanAccess::Index { ordered: true, .. }))
            && !block.distinct;
        [
            (block.limit.is_some() || block.offset.is_some()).then_some(Parent::Operation("Limit")),
            (!block.locking.is_empty()).then_some(Parent::Operation("LockRows")),
            (!scan.sort_keys.is_empty()).then_some(Parent::Sort),
            (!projection).then_some(Parent::Operation(node)),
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
    if let ScanAccess::Index {
        name, direction, ..
    } = &scan.access
    {
        if *direction == uqa_sql::result::PhysicalScanDirection::Backward {
            text.push_str(" ")?;
            text.push_str(direction.label())?;
        }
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
    let mut parents = parents(body, scan);
    let Some(root) = parents.next() else {
        return fields(plan, scan, verbose, control);
    };
    root.fields(plan, scan, control)?;
    children(plan, scan, verbose, &mut parents, control)
}

fn children<'a, 'c>(
    plan: &mut Object<'a, 'c>,
    scan: &'a RelationScan,
    verbose: bool,
    parents: &mut impl Iterator<Item = Parent>,
    control: ProductionControl<'c>,
) -> Result<(), SQLError> {
    let mut child = Object::new(control);
    if let Some(parent) = parents.next() {
        parent.fields(&mut child, scan, control)?;
        children(&mut child, scan, verbose, parents, control)?;
    } else {
        fields(&mut child, scan, verbose, control)?;
    }
    child.insert("Parent Relationship", Property::Text("Outer"))?;
    plan.insert("Plans", array(control, [child.finish()])?)
}

fn fields<'a, 'c>(
    plan: &mut Object<'a, 'c>,
    scan: &'a RelationScan,
    verbose: bool,
    control: ProductionControl<'c>,
) -> Result<(), SQLError> {
    plan.insert("Node Type", Property::Text(scan.access.label()))?;
    if let ScanAccess::Index {
        name, direction, ..
    } = &scan.access
    {
        plan.insert("Scan Direction", Property::Text(direction.label()))?;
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
    if let ScanAccess::Bitmap { name } = &scan.access {
        let mut index = Object::new(control);
        index.insert("Node Type", Property::Text(ScanAccess::BITMAP_INDEX))?;
        index.insert("Index Name", Property::Text(name))?;
        index.insert("Parent Relationship", Property::Text("Outer"))?;
        if let Some(condition) = &scan.condition {
            index.insert(ScanAccess::INDEX_CONDITION, Property::Text(condition))?;
        }
        plan.insert("Plans", array(control, [index.finish()])?)?;
    }
    Ok(())
}

fn indent(text: &mut ProductionString<'_>, depth: usize) -> Result<(), SQLError> {
    text.push_str("\n  ")?;
    for _ in 0..depth {
        text.push_str("      ")?;
    }
    Ok(())
}

pub(super) fn append_details(
    text: &mut ProductionString<'_>,
    scan: &RelationScan,
    depth: usize,
    control: ProductionControl<'_>,
) -> Result<(), SQLError> {
    if let Some(condition) = &scan.condition {
        indent(text, depth)?;
        text.push_str(scan.access.condition_label())?;
        text.push_str(": ")?;
        text.push_str(condition)?;
    }
    if let ScanAccess::Bitmap { name } = &scan.access {
        indent(text, depth)?;
        text.push_str("->  ")?;
        text.push_str(ScanAccess::BITMAP_INDEX)?;
        text.push_str(" on ")?;
        text.push_str(&quote_ident_with_control(name, &control)?)?;
        if let Some(condition) = &scan.condition {
            indent(text, depth + 1)?;
            text.push_str(ScanAccess::INDEX_CONDITION)?;
            text.push_str(": ")?;
            text.push_str(condition)?;
        }
    }
    Ok(())
}
