//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Derive diagnostics from the exact access retained by the executable.
//! Neither EXPLAIN nor the stream constructor asks a package to re-plan.
use super::Collector;
use uqa_sql::{
    ast::FunctionBinding,
    catalog::extensions::models::{CandidateCondition, SelectedModelAccess},
    result::explain::ExplainObject,
    SQLError,
};

impl Collector<'_, '_, '_> {
    pub(super) fn model_source(
        &mut self,
        binding: Option<&FunctionBinding>,
        path: &str,
    ) -> Result<(), SQLError> {
        let Some(scan) = binding.and_then(FunctionBinding::model_binding) else {
            return Ok(());
        };
        let Some(selected) = scan.access.as_ref() else {
            return Ok(());
        };
        let mut node = ExplainObject::new(self.control);
        node.label("Node Type", "Model Scan")?;
        node.text("Plan Path", path)?;
        node.text("Package", &selected.package)?;
        node.text("Semantic Revision", &selected.semantic_revision)?;
        node.number("Instance OID", scan.target.oid.get().into())?;
        node.number("Model ID", selected.generations.model.0.get().into())?;
        node.number("Format ID", selected.generations.format.0.get().into())?;
        node.number("Operation ID", scan.target.operation.get().into())?;
        node.number("Access ID", selected.path.0.get().into())?;
        node.number("Access Revision", selected.revision.get().into())?;
        node.number("Access Payload Bytes", selected.payload.len() as u64)?;
        node.number("Outer Arguments", selected.outer_arguments.into())?;
        node.number("Expression Arguments", selected.expression_arguments.into())?;
        if !selected.unique_key.is_empty() {
            node.text(
                "Unique Key",
                &self
                    .control
                    .format(format_args!("{:?}", selected.unique_key))?,
            )?;
        }
        if let Some(maximum) = selected.maximum_rows {
            node.number("Maximum Rows", maximum)?;
        }
        if let Some(first) = selected.order.first() {
            node.number("Leading Order Family", first.family.into())?;
            node.number("Leading Order Column", first.key.position.into())?;
        }

        node.number("Unknown Arguments", selected.unknown_arguments.into())?;
        node.number("Ordered Prefix", selected.ordered_prefix.into())?;
        if let Some(predicate) = selected.predicate {
            node.number("Rule ID", predicate.rule.get().into())?;
            node.number("Index Column", predicate.column.into())?;
            match predicate.condition {
                CandidateCondition::Equal { argument } => {
                    node.label("Predicate", "Equality")?;
                    node.number("Argument", argument.into())?;
                }
                CandidateCondition::HalfOpen { start, end } => {
                    node.label("Predicate", "Half-open interval")?;
                    node.number("Start Argument", start.into())?;
                    node.number("End Argument", end.into())?;
                }
            }
            node.label("Residual", "Recheck operation predicate")?;
        }
        if self.costs {
            node.number("Access Alternatives", selected.alternatives().len() as u64)?;
            Self::model_estimate(&mut node, selected)?;
        }
        self.output.push_produced(
            self.control
                .finish(node.finish()?, self.control.empty_reservation())?,
        )?;
        Ok(())
    }

    fn model_estimate(
        node: &mut ExplainObject<'_>,
        access: &SelectedModelAccess,
    ) -> Result<(), SQLError> {
        node.label(
            "Estimate Source",
            if access.generations.statistics.is_some() {
                "Model with ANALYZE statistics"
            } else {
                "Model without ANALYZE statistics"
            },
        )?;
        let work = access.work;
        node.number("Estimated Candidates", work.candidates)?;
        node.number("Estimated Rows", work.rows)?;
        node.number("Decoded Bytes", work.decoded_bytes)?;
        node.number("Comparisons", work.comparisons)?;
        node.number("Memory Bytes", work.memory_bytes)?;
        node.number("Spill Bytes", work.spill_bytes)?;
        let costs = access.costs;
        node.float("Startup Cost", costs.startup.get())?;
        node.float("Residual Cost", costs.residual.get())?;
        node.float("Total Cost", costs.total.get())?;
        node.float("Rescan Cost", costs.rescan.get())?;
        node.float("Sort Cost", costs.sort.get())?;
        Ok(())
    }
}
