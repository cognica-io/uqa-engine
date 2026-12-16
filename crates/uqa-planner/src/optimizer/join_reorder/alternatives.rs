//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! DPccp compares a join graph for each distinct set of model leaf
//! properties. A graph shares its predicates, aliases and borrowed column
//! statistics with the other graphs. No source moves before final selection.
use super::{
    JoinOrderOptimizer, LocalFilters, OptimizerResult, Produced, ProductionControl,
    RelationMetadata, SourcePlan,
};
use crate::{
    join_order::{JoinPredicateRef, JoinRelationRef},
    optimizer::models::source_access,
    JoinPlan,
};
use uqa_sql::{plan::MutableSourcePlan, SQLError};

/// An access assignment uses the same source positions as the join masks.
#[derive(Clone, Copy)]
pub(super) struct Accesses([usize; u64::BITS as usize]);

impl Accesses {
    fn advance(
        &mut self,
        atoms: &[&SourcePlan],
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        for (slot, atom) in self.0.iter_mut().zip(atoms).rev() {
            if let Some((_, access)) = source_access(atom) {
                // Only unparameterized hash-join inputs reach this search.
                // A hash build discards input order. For the same cardinality,
                // an earlier, cheaper input dominates when its startup and
                // rescan costs are also no greater.
                let choices = access.alternatives();
                *slot += 1;
                while let Some(candidate) = choices.get(*slot) {
                    control.check()?;
                    if !choices[..*slot].iter().any(|prior| {
                        prior.work.rows == candidate.work.rows
                            && prior.costs.total.get() <= candidate.costs.total.get()
                            && prior.costs.startup.get() <= candidate.costs.startup.get()
                            && prior.costs.rescan.get() <= candidate.costs.rescan.get()
                    }) {
                        return Ok(true);
                    }
                    *slot += 1;
                }
                *slot = 0;
            }
        }
        Ok(false)
    }

    pub(super) fn assign(
        &self,
        atoms: &mut [Option<MutableSourcePlan>],
        storage: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        for (index, atom) in atoms.iter_mut().enumerate() {
            let Some(atom) = atom else { continue };
            let Some((target, choice)) = source_access(atom) else {
                continue;
            };
            if choice.index() != self.0[index] {
                let next = choice.choose(self.0[index])?;
                atom.select_model_access(None, target, next, storage)?;
            }
        }
        Ok(())
    }

    fn leaf<'a>(
        &self,
        index: usize,
        atom: &'a SourcePlan,
        relation: &'a RelationMetadata<'_>,
        local: &LocalFilters,
    ) -> JoinRelationRef<'a> {
        let mut leaf = relation.as_join_relation();
        if let Some(estimate) = local.estimates[index] {
            leaf.cardinality = estimate.output_rows;
            leaf.access_cost = estimate.cost;
        }
        if let Some((_, access)) = source_access(atom) {
            let alternative = &access.alternatives()[self.0[index]];
            leaf.unique_column = alternative.unique_column.as_deref();
            let selectivity = if relation.cardinality > 0.0 {
                leaf.cardinality / relation.cardinality
            } else {
                1.0
            };
            let filter_cost = (leaf.access_cost - relation.access_cost).max(0.);
            leaf.cardinality = alternative.work.rows as f64 * selectivity;
            leaf.access_cost = alternative.costs.total.get() + filter_cost;
        }
        leaf
    }
}

pub(super) fn select(
    atoms: &[&SourcePlan],
    relations: &[RelationMetadata<'_>],
    predicates: &[JoinPredicateRef<'_>],
    local: &LocalFilters,
    control: &ProductionControl<'_>,
) -> OptimizerResult<(Produced<JoinPlan>, Accesses)> {
    let optimizer = JoinOrderOptimizer::new();
    let mut state = Accesses([0; u64::BITS as usize]);
    // Each call has its own finite proposal allowance. Keep the combined
    // search within the smallest participating model's work contract.
    let mut remaining = atoms
        .iter()
        .filter_map(|atom| source_access(atom).map(|(_, choice)| choice.search_steps.get()))
        .min()
        .unwrap_or(1);
    let mut best: Option<(Produced<JoinPlan>, Accesses)> = None;
    loop {
        control.check().map_err(SQLError::from)?;
        remaining = remaining.checked_sub(1).ok_or_else(|| SQLError::Routine {
            sqlstate: "54000".into(),
            message: "model join search limit exceeded".into(),
        })?;
        let tree = optimizer.select_relations_with_control(
            relations
                .iter()
                .enumerate()
                .map(|(i, relation)| state.leaf(i, atoms[i], relation, local)),
            predicates.iter().copied(),
            control,
        )?;
        if best
            .as_ref()
            .is_none_or(|(prior, _)| tree.cost < prior.cost)
        {
            best = Some((tree, state));
        }
        if !state.advance(atoms, control)? {
            break;
        }
    }
    Ok(best.expect("outer loop always visits a complete assignment"))
}
