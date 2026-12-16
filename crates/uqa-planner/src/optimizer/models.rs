//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind pure model proposals to physical sources in the ordinary optimizer.
//! The planner retains and compares each admissible access before materializing
//! the winning join tree. A stored definition only carries the logical address.
use super::{SourcePlan, SourceStatistics};
use std::panic::{catch_unwind, AssertUnwindSafe};
use uqa_core::memory::{ProductionControl, ProductionVec};
use uqa_sql::{
    ast::FunctionBinding,
    catalog::extensions::{
        models::{
            AccessPath, AccessPathID, AccessProposal, ModelArgument, ModelCostUnits, ModelCosts,
            ModelField, ModelOptimizer, ModelPlanning, ModelWork, OperationEffect, OrderedColumn,
            PlanningDefinition, SectionKind, SelectedModelAccess, WorkCost,
        },
        BoundModelScan, ModelChoice, ModelSignature,
    },
    plan::{MutableSourcePlan, QueryBlockPlan},
    SQLError, ScalarExpr,
};

mod admission;
mod costs;
mod order;
mod properties;

fn invalid(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message: format!("invalid model optimizer result: {message}"),
    }
}

pub(super) fn select(
    source: &mut MutableSourcePlan,
    block: Option<&QueryBlockPlan>,
    statistics: &dyn SourceStatistics,
    work: &ProductionControl<'_>,
    storage: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let (group, count) = match &**source {
        SourcePlan::Function { .. } => (false, 1),
        SourcePlan::FunctionGroup { functions, .. } => (true, functions.len()),
        _ => return Ok(()),
    };
    for index in 0..count {
        work.check()?;
        let (binding, args, aliases) = match &**source {
            SourcePlan::Function {
                binding,
                args,
                column_aliases,
                ..
            } => (binding, args, column_aliases),
            SourcePlan::FunctionGroup { functions, .. } => {
                let function = &functions[index];
                (&function.binding, &function.args, &function.column_aliases)
            }
            _ => unreachable!(),
        };
        let Some(target) = binding.as_ref().and_then(FunctionBinding::model_scan) else {
            continue;
        };
        let arguments = args
            .get(ModelSignature::SELECTORS.len()..)
            .ok_or_else(|| invalid("missing scan arguments"))?;
        let mut choice = None;
        statistics.visit_model_source(target, &mut |definition, hook| {
            let Some(hook) = hook else { return Ok(()) };
            if definition.target != target
                || choice.is_some()
                || definition.operation.id.0 != target.operation
                || definition.operation.arguments.len() != arguments.len()
            {
                return Err(invalid("inconsistent operation selection"));
            }
            let call = Input {
                definition,
                arguments,
                aliases,
                block: if group { None } else { block },
                qualifier: source.visible_qualifier(),
            };
            choice = Some(
                catch_unwind(AssertUnwindSafe(|| call.search(hook, work)))
                    .map_err(|_| SQLError::Internal("model optimizer panicked".into()))??,
            );
            Ok(())
        })?;
        if let Some(choice) = choice {
            source.select_model_access(group.then_some(index), target, choice, storage)?;
        }
    }
    Ok(())
}

struct Input<'a> {
    definition: PlanningDefinition<'a>,
    arguments: &'a [ScalarExpr],
    aliases: &'a [String],
    block: Option<&'a QueryBlockPlan>,
    qualifier: Option<&'a str>,
}

impl Input<'_> {
    fn search(
        &self,
        hook: &dyn ModelOptimizer,
        control: &ProductionControl<'_>,
    ) -> Result<ModelChoice, SQLError> {
        let OperationEffect::Scan {
            columns,
            paths,
            default_path,
        } = &self.definition.operation.effect
        else {
            return Err(invalid("command in scan planning"));
        };
        let mut values = ProductionVec::new(*control);
        for argument in self.arguments {
            let literal = uqa_sql::ir::literal_value_with_control(argument, control)?;
            values.push_produced(control.finish(literal, control.empty_reservation())?)?;
        }
        let mut arguments = ProductionVec::new(*control);
        for (expression, literal) in self.arguments.iter().zip(values.iter()) {
            let argument = match literal {
                Some(value) => ModelArgument::Known(value),
                None => {
                    let mut outer = false;
                    expression.try_visit_columns(&mut |_| {
                        control.check()?;
                        outer = true;
                        Ok::<_, SQLError>(())
                    })?;
                    if outer {
                        ModelArgument::Outer
                    } else if expression.contains_parameter() {
                        ModelArgument::Parameter
                    } else {
                        ModelArgument::Expression
                    }
                }
            };
            arguments.push_copy(argument)?;
        }
        let order = self.required_order(columns, control)?;
        // The hook may exploit a prefix, but only the complete ordering
        // can eliminate the final sort.
        let required_keys = self.block.map_or(0, |block| block.order_by.len());
        let input = ModelPlanning {
            definition: self.definition,
            arguments: &arguments,
            order: &order,
            units: costs::units(),
            control,
        };
        let properties = properties::Key::check(
            &input,
            columns,
            self.aliases,
            hook.derive_properties(&input)?,
        )?;
        let choices = admission::enumerate(&input, hook, paths, *default_path)?;
        let mut alternatives = ProductionVec::new(*control);
        for choice in choices.iter() {
            control.check()?;
            let path = paths
                .iter()
                .find(|path| path.id == choice.path)
                .ok_or_else(|| invalid("undeclared path"))?;
            let proposal = choice.borrowed();
            let estimate = hook.estimate(&input, path, proposal)?;
            let selected =
                costs::estimate(&input, path, proposal, estimate, &properties, required_keys)?;
            alternatives.push_produced(selected)?;
        }
        let (mut alternatives, memory) = alternatives.finish()?.into_parts();
        alternatives.sort_unstable_by(costs::compare);
        ModelChoice::new(control.finish(alternatives, memory)?, 0, control)
    }

    fn required_order<'a>(
        &self,
        columns: &[ModelField],
        control: &ProductionControl<'a>,
    ) -> Result<ProductionVec<'a, OrderedColumn>, SQLError> {
        let mut result = ProductionVec::new(*control);
        let Some(block) = self.block else {
            return Ok(result);
        };
        if !matches!(block.compute, uqa_sql::plan::ComputePlan::Project)
            || !block.group_by.is_empty()
            || block.distinct
            || !block.distinct_on.is_empty()
            || !block.windows.is_empty()
        {
            return Ok(result);
        }
        for order in &block.order_by {
            control.check()?;
            let name = match &order.expr {
                ScalarExpr::Column(name)
                    if !block
                        .projections
                        .iter()
                        .any(|p| p.alias.as_deref() == Some(name)) =>
                {
                    name
                }
                ScalarExpr::QualifiedColumn { qualifier, column }
                    if self.qualifier == Some(qualifier) =>
                {
                    column
                }
                _ => break,
            };
            let mut matches = columns.iter().enumerate().filter(|(i, field)| {
                self.aliases.get(*i).unwrap_or(&field.name).as_str() == name.as_str()
            });
            let (Some((position, _)), None) = (matches.next(), matches.next()) else {
                break;
            };
            result.push_copy(OrderedColumn {
                position: u32::try_from(position).map_err(|_| invalid("column position"))?,
                descending: order.descending,
                nulls_first: order.nulls.as_ref().map_or(order.descending, |nulls| {
                    matches!(nulls, uqa_sql::ast::NullsOrder::First)
                }),
            })?;
        }
        Ok(result)
    }
}

pub(crate) fn source_access(source: &SourcePlan) -> Option<(BoundModelScan, &ModelChoice)> {
    let SourcePlan::Function { binding, .. } = source else {
        return None;
    };
    let model = binding.as_ref()?.model_binding()?;
    Some((model.target, model.access.as_ref()?))
}
