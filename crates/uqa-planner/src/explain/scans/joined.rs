//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Render joins from the selected input order and the same base scans as a standalone query.

use super::{
    append_scan_details, array, fields, indent, list, scan_output, scan_text, text_list, Object,
    Property, OUTPUT,
};
use crate::explain::estimates;
use uqa_core::memory::{Produced, ProductionControl, ProductionSmallVec, ProductionString};
use uqa_sql::{
    ast::JoinKind,
    explain::ExplainSettings,
    plan::JoinExecutionStrategy,
    result::{
        explain::{JoinAccess, JoinInput},
        ExplainPhysicalPlan,
    },
    SQLError,
};

const HASH_COND: &str = "Hash Cond";
const JOIN_FILTER: &str = "Join Filter";

fn sort_method(method: uqa_sql::result::explain::SortMethod) -> &'static str {
    use uqa_sql::result::explain::SortMethod;
    match method {
        SortMethod::Heap => "heapsort",
        SortMethod::ExternalMerge => "external merge",
    }
}

fn condition_label(strategy: JoinExecutionStrategy) -> &'static str {
    if strategy.hash_build_left().is_some() {
        HASH_COND
    } else if matches!(strategy, JoinExecutionStrategy::Merge { .. }) {
        "Merge Cond"
    } else {
        JOIN_FILTER
    }
}

fn kind_name(kind: JoinKind) -> &'static str {
    match kind {
        JoinKind::Left => "Left",
        JoinKind::Right => "Right",
        JoinKind::Full => "Full",
        JoinKind::Inner | JoinKind::Cross => "Inner",
    }
}

fn label(strategy: JoinExecutionStrategy) -> &'static str {
    if strategy.hash_build_left().is_some() {
        "Hash Join"
    } else if matches!(strategy, JoinExecutionStrategy::Merge { .. }) {
        "Merge Join"
    } else {
        "Nested Loop"
    }
}

fn preparation(strategy: JoinExecutionStrategy) -> Option<&'static str> {
    match strategy {
        JoinExecutionStrategy::Hash | JoinExecutionStrategy::HashBuildLeft => Some("Hash"),
        JoinExecutionStrategy::Merge { .. } => Some("Sort"),
        _ => None,
    }
}

fn targets(input: &JoinInput) -> &[String] {
    match &input.access {
        JoinAccess::Relation(scan) => scan_output(scan),
        JoinAccess::Join { output, .. } => output.as_deref().map_or(&[], Vec::as_slice),
    }
}

fn relationship<'a>(
    mut plan: Object<'a, '_>,
    side: &'static str,
) -> Result<Property<'a>, SQLError> {
    plan.insert("Parent Relationship", Property::Text(side))?;
    plan.finish()
}

fn missing() -> SQLError {
    SQLError::Internal("incomplete physical join description".into())
}

pub(in crate::explain) fn structured<'a, 'c>(
    root: &mut Object<'a, 'c>,
    inputs: &'a [JoinInput],
    physical: &ExplainPhysicalPlan,
    settings: &ExplainSettings,
    analysis: Option<&uqa_sql::result::ExplainAnalysis>,
    control: ProductionControl<'c>,
) -> Result<(), SQLError> {
    let mut completed = ProductionSmallVec::<[Option<Object<'a, 'c>>; 0]>::new(control);
    completed.reserve(inputs.len())?;
    for _ in inputs {
        completed.push(None)?;
    }
    for (slot, input) in inputs.iter().enumerate().rev() {
        control.check()?;
        let mut node = Object::new(control);
        match &input.access {
            JoinAccess::Relation(scan) => fields(&mut node, scan, settings.verbose, control)?,
            JoinAccess::Join {
                kind,
                strategy,
                outer,
                inner,
                inner_unique,
                condition,
                sort_key,
                output,
            } => {
                node.insert("Node Type", Property::Text(label(*strategy)))?;
                node.insert("Join Type", Property::Text(kind_name(*kind)))?;
                if let Some(output) = output {
                    list(&mut node, OUTPUT, output, control)?;
                }
                node.insert("Inner Unique", Property::Bool(*inner_unique))?;
                let outer = completed[*outer].take().ok_or_else(missing)?;
                let mut build = completed[*inner].take().ok_or_else(missing)?;
                if let Some(cond) = condition {
                    node.insert(condition_label(*strategy), Property::Text(cond))?;
                }
                if let Some(label) = preparation(*strategy) {
                    let mut prepared = Object::new(control);
                    prepared.insert("Node Type", Property::Text(label))?;
                    list(&mut prepared, OUTPUT, targets(&inputs[*inner]), control)?;
                    if let Some(key) = sort_key {
                        list(
                            &mut prepared,
                            super::SORT_KEY,
                            std::slice::from_ref(&**key),
                            control,
                        )?;
                    }
                    if let Some(info) = physical.estimates.get(1 + inner) {
                        let mut cost = info.estimate;
                        if sort_key.is_some() {
                            crate::plan_cost::PlanCost::full_sort_estimate(&mut cost);
                        } else {
                            cost.startup = cost.total;
                        }
                        estimates::fields(&mut prepared, cost)?;
                    }
                    if let Some(metrics) = analysis.and_then(|a| a.join_metrics.as_ref()) {
                        crate::explain::measurements::properties(
                            &mut prepared,
                            metrics[slot].preparation,
                            settings.timing,
                        )?;
                        if let Some(method) = metrics[slot].sort_method {
                            prepared.insert("Sort Method", Property::Text(sort_method(method)))?;
                        }
                    }
                    prepared.insert("Plans", array(control, [relationship(build, "Outer")])?)?;
                    build = prepared;
                }
                node.insert(
                    "Plans",
                    array(
                        control,
                        [relationship(outer, "Outer"), relationship(build, "Inner")],
                    )?,
                )?;
            }
        }
        if slot == 0 {
            *root = node;
        } else {
            if let Some(info) = physical.estimates.get(1 + slot) {
                estimates::fields(&mut node, info.estimate)?;
            }
            if let Some(metrics) = analysis.and_then(|a| a.join_metrics.as_ref()) {
                crate::explain::measurements::properties(
                    &mut node,
                    metrics[slot].source,
                    settings.timing,
                )?;
            }
            completed[slot] = Some(node);
        }
    }
    Ok(())
}

pub(in crate::explain) fn text(
    physical: &ExplainPhysicalPlan,
    settings: &ExplainSettings,
    analysis: Option<&uqa_sql::result::ExplainAnalysis>,
    control: ProductionControl<'_>,
) -> Result<Produced<String>, SQLError> {
    let mut text = ProductionString::new(control);
    let inputs = physical.join_inputs.as_ref().ok_or_else(missing)?;
    let mut pending = ProductionSmallVec::<[(usize, usize, bool); 8]>::new(control);
    pending.push((0, 0, false))?;
    while let Some((slot, depth, preparing)) = pending.pop() {
        control.check()?;
        let input = &inputs[slot];
        if depth > 0 {
            indent(&mut text, depth - 1)?;
            text.push_str("->  ")?;
        }
        let metrics = analysis.and_then(|a| a.join_metrics.as_ref());
        if preparing {
            let inner = append_preparation(
                &mut text,
                inputs,
                slot,
                depth,
                metrics.map(|m| m.as_slice()),
                settings.timing,
            )?;
            pending.push((inner, depth + 1, false))?;
            continue;
        }
        match &input.access {
            JoinAccess::Relation(scan) => {
                scan_text(&mut text, scan, settings.verbose, control)?;
                append_scan_details(&mut text, scan, depth, control)?;
            }
            JoinAccess::Join {
                kind,
                strategy,
                outer,
                inner,
                inner_unique,
                condition,
                ..
            } => {
                if matches!(kind, JoinKind::Inner | JoinKind::Cross) {
                    text.push_str(label(*strategy))?;
                } else {
                    text.push_str(if strategy.hash_build_left().is_some() {
                        "Hash "
                    } else if matches!(strategy, JoinExecutionStrategy::Merge { .. }) {
                        "Merge "
                    } else {
                        "Nested Loop "
                    })?;
                    text.push_str(kind_name(*kind))?;
                    text.push_str(" Join")?;
                }
                text_list(&mut text, depth, OUTPUT, targets(input))?;
                if settings.verbose && *inner_unique {
                    indent(&mut text, depth)?;
                    text.push_str("Inner Unique: true")?;
                }
                if let Some(cond) = condition {
                    indent(&mut text, depth)?;
                    text.push_str(condition_label(*strategy))?;
                    text.push_str(": ")?;
                    text.push_str(cond)?;
                }
                let prepare = preparation(*strategy).is_some();
                pending.push((if prepare { slot } else { *inner }, depth + 1, prepare))?;
                pending.push((*outer, depth + 1, false))?;
            }
        }
        if slot != 0 {
            if let Some(m) = metrics {
                crate::explain::measurements::append_at(
                    &mut text,
                    m[slot].source,
                    settings.timing,
                    depth,
                )?;
            }
        }
    }
    Ok(text.finish()?)
}

fn append_preparation(
    text: &mut ProductionString<'_>,
    inputs: &[JoinInput],
    slot: usize,
    depth: usize,
    metrics: Option<&[uqa_sql::result::explain::JoinMetrics]>,
    timing: bool,
) -> Result<usize, SQLError> {
    let JoinAccess::Join {
        inner,
        strategy,
        ref sort_key,
        ..
    } = inputs[slot].access
    else {
        return Err(missing());
    };
    text.push_str(preparation(strategy).ok_or_else(missing)?)?;
    if let Some(m) = metrics {
        crate::explain::measurements::append_at(text, m[slot].preparation, timing, depth)?;
        if let Some(method) = m[slot].sort_method {
            indent(text, depth)?;
            text.push_str("Sort Method: ")?;
            text.push_str(sort_method(method))?;
        }
    }
    let input = &inputs[inner];
    text_list(text, depth, OUTPUT, targets(input))?;
    if let Some(key) = sort_key {
        text_list(text, depth, super::SORT_KEY, std::slice::from_ref(&**key))?;
    }
    Ok(inner)
}
