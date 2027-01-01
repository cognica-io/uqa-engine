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
    result::explain::{RelationScan, ScanAccess, ScanReduction},
    SQLError,
};

pub(super) mod joined;

const SORT_KEY: &str = "Sort Key";
const GROUP_KEY: &str = "Group Key";
const PRESORTED_KEY: &str = "Presorted Key";
pub(super) const OUTPUT: &str = "Output";

pub(super) fn text_list(
    text: &mut ProductionString<'_>,
    depth: usize,
    label: &str,
    values: &[String],
) -> Result<(), SQLError> {
    if values.is_empty() {
        return Ok(());
    }
    indent(text, depth)?;
    text.push_str(label)?;
    text.push_str(": ")?;
    for (index, value) in values.iter().enumerate() {
        if index != 0 {
            text.push_str(", ")?;
        }
        text.push_str(value)?;
    }
    Ok(())
}

fn list<'a>(
    plan: &mut Object<'a, '_>,
    label: &'static str,
    values: &'a [String],
    control: ProductionControl<'_>,
) -> Result<(), SQLError> {
    if values.is_empty() {
        return Ok(());
    }
    plan.insert(
        label,
        array(
            control,
            values.iter().map(|value| Ok(Property::Text(value))),
        )?,
    )
}

fn scan_output(scan: &RelationScan) -> &[String] {
    scan.targets.as_ref().map_or(&[], |targets| {
        targets.input.as_ref().unwrap_or(&targets.output).as_slice()
    })
}

pub(super) enum Parent {
    Operation(&'static str),
    Limit,
    LockRows,
    Sort { incremental: bool },
}

impl Parent {
    fn label(&self) -> &'static str {
        match self {
            Self::Operation(name) => name,
            Self::Limit => "Limit",
            Self::LockRows => "LockRows",
            Self::Sort { incremental: false } => "Sort",
            Self::Sort { incremental: true } => "Incremental Sort",
        }
    }

    pub(super) fn write_text(
        &self,
        output: &mut ProductionString<'_>,
        scan: &RelationScan,
        depth: usize,
    ) -> Result<(), SQLError> {
        let hashed = matches!(self, Self::Operation(_))
            && matches!(scan.reduction, Some(ScanReduction::Hashed(_)));
        output.push_str(if hashed {
            "HashAggregate"
        } else {
            self.label()
        })?;
        if let Some(targets) = &scan.targets {
            text_list(output, depth, OUTPUT, &targets.output)?;
        }
        if let (Self::Operation(_), Some(ScanReduction::Hashed(keys))) = (self, &scan.reduction) {
            text_list(output, depth, GROUP_KEY, keys)?;
        }
        if matches!(self, Self::Sort { .. }) {
            text_list(output, depth, SORT_KEY, &scan.sort_keys)?;
            if let Some(key) = &scan.presorted_key {
                text_list(output, depth, PRESORTED_KEY, std::slice::from_ref(&**key))?;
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
        if let Some(targets) = &scan.targets {
            list(plan, OUTPUT, &targets.output, control)?;
        }
        if let (Self::Operation(_), Some(reduction)) = (self, &scan.reduction) {
            let strategy = match reduction {
                ScanReduction::Plain => Some("Plain"),
                ScanReduction::Hashed(keys) => {
                    list(plan, GROUP_KEY, keys, control)?;
                    Some("Hashed")
                }
                ScanReduction::Unique => None,
            };
            if let Some(strategy) = strategy {
                plan.insert("Strategy", Property::Text(strategy))?;
                plan.insert("Partial Mode", Property::Text("Simple"))?;
            }
        }
        if matches!(self, Self::Sort { .. }) {
            list(plan, SORT_KEY, &scan.sort_keys, control)?;
            if let Some(key) = &scan.presorted_key {
                list(plan, PRESORTED_KEY, std::slice::from_ref(&**key), control)?;
            }
        }
        Ok(())
    }
}

/// The outer operations wrap the base access in plan order. The same
/// path feeds text indentation and structured child relationships.
pub(super) fn parents(
    body: &UnifiedPlan,
    scan: &RelationScan,
) -> impl DoubleEndedIterator<Item = Parent> {
    let block = match body {
        UnifiedPlan::Query(query) => match &query.root {
            RelationalPlan::QueryBlock(block) => Some((block, super::query_node_type(query))),
            _ => None,
        },
        UnifiedPlan::Command(_) => None,
    };
    let wrappers = block.map_or([None, None, None, None], |(block, node)| {
        let projection = block.projects_input();
        let node = match block.compute {
            ComputePlan::Window => "WindowAgg",
            ComputePlan::Aggregate => "Aggregate",
            ComputePlan::Project if matches!(scan.reduction, Some(ScanReduction::Unique)) => {
                "Unique"
            }
            ComputePlan::Project if block.distinct || !block.group_by.is_empty() => "Aggregate",
            ComputePlan::Project => node,
        };
        [
            (block.limit.is_some() || block.offset.is_some()).then_some(Parent::Limit),
            (!block.locking.is_empty()).then_some(Parent::LockRows),
            (!scan.sort_keys.is_empty()).then_some(Parent::Sort {
                incremental: scan.presorted_key.is_some(),
            }),
            (!projection).then_some(Parent::Operation(node)),
        ]
    });
    wrappers.into_iter().flatten()
}

pub(super) fn text(
    body: &UnifiedPlan,
    scan: &RelationScan,
    verbose: bool,
    control: ProductionControl<'_>,
) -> Result<Produced<String>, SQLError> {
    let mut text = ProductionString::new(control);
    for (depth, parent) in parents(body, scan).enumerate() {
        parent.write_text(&mut text, scan, depth)?;
        text.push_str("\n")?;
        for _ in 0..depth {
            text.push_str("      ")?;
        }
        text.push_str("  ->  ")?;
    }
    scan_text(&mut text, scan, verbose, control)?;
    Ok(text.finish()?)
}

fn scan_text(
    text: &mut ProductionString<'_>,
    scan: &RelationScan,
    verbose: bool,
    control: ProductionControl<'_>,
) -> Result<(), SQLError> {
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
    Ok(())
}

pub(super) fn node<'a, 'c>(
    plan: &mut Object<'a, 'c>,
    body: &UnifiedPlan,
    physical: &'a uqa_sql::result::ExplainPhysicalPlan,
    settings: &uqa_sql::explain::ExplainSettings,
    analysis: Option<&uqa_sql::result::ExplainAnalysis>,
    control: ProductionControl<'c>,
) -> Result<(), SQLError> {
    let verbose = settings.verbose;
    if let Some(inputs) = &physical.join_inputs {
        return joined::structured(plan, inputs, physical, settings, analysis, control);
    }
    let Some(scan) = &physical.scan else {
        let operator = match body {
            UnifiedPlan::Query(query) => super::query_node_type(query),
            UnifiedPlan::Command(command) => command.name(),
        };
        plan.insert("Node Type", Property::Text(operator))?;
        if let Some(targets) = &physical.result_output {
            list(plan, OUTPUT, targets, control)?;
        }
        return Ok(());
    };
    fields(plan, scan, verbose, control)?;
    if let Some(report) = analysis {
        super::measurements::filter_properties(plan, report.root)?;
        if let Some(execution) = report.direct_scan() {
            if parents(body, scan).next().is_some() {
                super::measurements::properties(plan, execution.metrics, settings.timing)?;
            }
            if let Some(projection) = execution.projection {
                plan.insert("Heap Fetches", Property::Unsigned(projection.heap_fetches))?;
            }
        }
    }
    if let Some(input) = &scan.initialization {
        let plans = input.plans.iter().enumerate().map(|(slot, init)| {
            use uqa_sql::result::explain::InitPlan;
            let mut child = Object::new(control);
            if let Some(inner) = &init.scan {
                fields(&mut child, inner, verbose, control)?;
            } else {
                child.insert("Node Type", Property::Text("Result"))?;
                if let Some(output) = &init.result_output {
                    list(&mut child, OUTPUT, output, control)?;
                }
            }
            child.insert(
                "Parent Relationship",
                Property::Text(InitPlan::RELATIONSHIP),
            )?;
            child.insert(
                "Subplan Name",
                Property::OwnedText(control.format(format_args!("{}", InitPlan(slot)))?),
            )?;
            if let Some(estimates) = &input.estimates {
                super::estimates::fields(&mut child, estimates[slot])?;
            }
            if let Some(metrics) = analysis.and_then(|report| report.initializers.as_ref()) {
                super::measurements::properties(
                    &mut child,
                    metrics.metrics(InitPlan(slot))?,
                    settings.timing,
                )?;
            }
            child.finish()
        });
        plan.insert("Plans", array(control, plans)?)?;
    }
    let mut estimates = scan
        .children
        .as_deref()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .rev();
    for parent in parents(body, scan).rev() {
        if let Some(estimate) = estimates.next() {
            super::estimates::fields(plan, *estimate)?;
        }
        plan.insert("Parent Relationship", Property::Text("Outer"))?;
        let child = std::mem::replace(plan, Object::new(control));
        parent.fields(plan, scan, control)?;
        plan.insert("Plans", array(control, [child.finish()])?)?;
    }
    Ok(())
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
    list(plan, OUTPUT, scan_output(scan), control)?;
    if let Some(condition) = &scan.condition {
        plan.insert(scan.access.condition_label(), Property::Text(condition))?;
    }
    if let Some(filter) = &scan.filter {
        plan.insert("Filter", Property::Text(filter))?;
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

pub(super) fn indent(text: &mut ProductionString<'_>, depth: usize) -> Result<(), SQLError> {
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
    settings: &uqa_sql::explain::ExplainSettings,
    analysis: Option<&uqa_sql::result::ExplainAnalysis>,
    control: ProductionControl<'_>,
) -> Result<(), SQLError> {
    append_scan_details(text, scan, depth, control)?;
    if let Some(report) = analysis {
        super::measurements::append_filter(text, report.root, depth)?;
        if let Some(execution) = report.direct_scan() {
            if depth > 0 {
                super::measurements::append_at(text, execution.metrics, settings.timing, depth)?;
            }
            if let Some(projection) = execution.projection {
                use std::fmt::Write as _;
                indent(text, depth)?;
                let _ = write!(text, "Heap Fetches: {}", projection.heap_fetches);
            }
        }
    }
    if let Some(initialization) = &scan.initialization {
        for (slot, init) in initialization.plans.iter().enumerate() {
            indent(text, depth)?;
            text.push_str(
                &control.format(format_args!("{}", uqa_sql::result::explain::InitPlan(slot)))?,
            )?;
            indent(text, depth + 1)?;
            text.push_str("->  ")?;
            if let Some(inner) = &init.scan {
                scan_text(text, inner, settings.verbose, control)?;
                append_scan_details(text, inner, depth + 2, control)?;
            } else {
                text.push_str("Result")?;
                if let Some(targets) = &init.result_output {
                    text_list(text, depth + 2, OUTPUT, targets)?;
                }
            }
            if let Some(metrics) = analysis.and_then(|report| report.initializers.as_ref()) {
                let input = uqa_sql::result::explain::InitPlan(slot);
                super::measurements::append_at(
                    text,
                    metrics.metrics(input)?,
                    settings.timing,
                    depth + 2,
                )?;
            }
        }
    }
    Ok(())
}

fn append_scan_details(
    text: &mut ProductionString<'_>,
    scan: &RelationScan,
    depth: usize,
    control: ProductionControl<'_>,
) -> Result<(), SQLError> {
    text_list(text, depth, OUTPUT, scan_output(scan))?;
    if let Some(condition) = &scan.condition {
        indent(text, depth)?;
        text.push_str(scan.access.condition_label())?;
        text.push_str(": ")?;
        text.push_str(condition)?;
    }
    if let Some(filter) = &scan.filter {
        indent(text, depth)?;
        text.push_str("Filter: ")?;
        text.push_str(filter)?;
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
