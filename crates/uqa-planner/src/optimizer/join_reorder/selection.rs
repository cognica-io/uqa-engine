//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared borrowed search selects the same graph before either ordinary or mutable owners move sources.

use super::{
    estimate_local_filters, flatten_reorderable_inner_join, implied_join_predicates,
    join_predicate, ColumnOwners, OptimizerResult, Produced, ProductionControl, ProductionSmallVec,
    ProductionVec, RelationMetadata, ScalarExpr, SourcePlan, SourceStatistics,
    DEFAULT_JOIN_CARDINALITY,
};
use crate::join_graph::MAX_JOIN_RELATIONS;

pub(super) struct SelectedGraph<'a> {
    pub tree: Produced<crate::JoinPlan>,
    pub accesses: super::alternatives::Accesses,
    pub masks: Produced<Vec<u64>>,
    pub inferred: Produced<Vec<&'a ScalarExpr>>,
    pub original_count: usize,
}

pub(super) fn select_graph<'a>(
    source: &SourcePlan,
    external_predicates: &[&'a ScalarExpr],
    statistics: &dyn SourceStatistics,
    control: &ProductionControl<'_>,
) -> OptimizerResult<Option<SelectedGraph<'a>>> {
    let mut atoms = ProductionSmallVec::<[&SourcePlan; MAX_JOIN_RELATIONS]>::new(*control);
    let mut expressions = ProductionVec::new(*control);
    if !flatten_reorderable_inner_join(source, &mut atoms, &mut expressions, control)?
        || !(2..=MAX_JOIN_RELATIONS).contains(&atoms.len())
    {
        return Ok(None);
    }

    let Some((mut relation_storage, relation_tables)) =
        relation_metadata::<MAX_JOIN_RELATIONS>(&atoms, statistics)
    else {
        return Ok(None);
    };
    let relations = &mut relation_storage[..atoms.len()];
    let column_owners = ColumnOwners::new(relations);
    let local = estimate_local_filters(
        relations,
        external_predicates,
        &column_owners,
        &relation_tables,
        statistics,
        control,
    )?;

    // SQL's comma-separated FROM form lowers to a tree of cross joins while
    // its join equalities remain in the query-block WHERE expression. Treat
    // only top-level conjunctive column equalities as join-graph edges. The
    // WHERE expression stays in place as a post-join semantic guard; adding
    // the same equality to the hash join changes evaluation shape, not rows.
    let mut inferred = ProductionVec::new(*control);
    for expression in external_predicates {
        let decisions = implied_join_predicates(expression, &column_owners, control)?;
        for (_, decision) in &decisions {
            inferred
                .push_copy(*decision)
                .map_err(uqa_sql::SQLError::from)?;
        }
    }

    let relation_metadata = &*relations;
    let original_count = expressions.len();
    let count = original_count
        .checked_add(inferred.len())
        .ok_or(uqa_core::memory::MemoryError::SizeOverflow)
        .map_err(uqa_sql::SQLError::from)?;
    let mut masks = ProductionVec::new(*control);
    masks.reserve(count).map_err(uqa_sql::SQLError::from)?;
    let mut graph_predicates = ProductionVec::new(*control);
    for expression in expressions.iter().copied().chain(inferred.iter().copied()) {
        control.check().map_err(uqa_sql::SQLError::from)?;
        let graph_predicate = join_predicate(expression, &column_owners);
        let mut relations = 0;
        if let Some(mut predicate) = graph_predicate {
            for alias in [predicate.left_alias, predicate.right_alias] {
                relations |= 1_u64
                    << column_owners
                        .alias_index(alias)
                        .expect("resolved join alias");
            }
            predicate.lookup_columns = lookup_columns(
                &predicate,
                &atoms,
                &column_owners,
                statistics,
                local.retrieval_sources,
            );
            if local.heap_costs {
                predicate.heap = Some(price_probes(
                    &predicate,
                    &column_owners,
                    relation_metadata,
                    &relation_tables,
                    statistics,
                    Some(&local),
                )?);
            }
            graph_predicates
                .push_copy(predicate)
                .map_err(uqa_sql::SQLError::from)?;
        }
        masks
            .push_copy(relations)
            .map_err(uqa_sql::SQLError::from)?;
    }

    let (selected, accesses) =
        super::alternatives::select(&atoms, relations, &graph_predicates, &local, control)?;
    Ok(Some(SelectedGraph {
        tree: selected,
        accesses,
        masks: masks.finish().map_err(uqa_sql::SQLError::from)?,
        inferred: inferred.finish().map_err(uqa_sql::SQLError::from)?,
        original_count,
    }))
}

/// Compare like units throughout the graph. Sources with retrieval work or
/// predicates outside the heap model retain the operator cost model together.
pub(super) fn heap_inputs(
    relations: &[RelationMetadata<'_>],
    tables: &[Option<&str>],
    groups: &super::inputs::PredicateGroups<'_, '_>,
    statistics: &dyn SourceStatistics,
    control: &ProductionControl<'_>,
) -> OptimizerResult<Option<super::LocalFilters>> {
    let mut singleton_inputs = 0;
    let mut estimates = [None; MAX_JOIN_RELATIONS];
    for (slot, relation) in relations.iter().enumerate() {
        control.check().map_err(uqa_sql::SQLError::from)?;
        let Some(table) = tables[slot] else {
            return Ok(None);
        };
        let predicate = match groups[slot]
            .as_deref()
            .expect("predicate bucket for relation")
        {
            [] => None,
            [term] => Some(*term),
            _ => return Ok(None),
        };
        let Some(path) = crate::plan_cost::heap_join_scan(
            statistics,
            table,
            relation.cardinality as u64,
            predicate,
            control,
        )?
        else {
            return Ok(None);
        };
        if predicate.is_some() {
            // heap_join_scan admitted only an equality on a unique key.
            singleton_inputs |= 1_u64 << slot;
        }
        estimates[slot] = Some(crate::LocalAccessEstimate {
            output_rows: path.rows,
            cost: path.execution,
            paradigm: crate::AccessParadigm::Relational,
        });
    }
    Ok(Some(super::LocalFilters {
        estimates,
        retrieval_sources: 0,
        singleton_inputs,
        heap_costs: true,
    }))
}

fn price_probes(
    predicate: &crate::join_order::JoinPredicateRef<'_>,
    column_owners: &ColumnOwners<'_>,
    relation_metadata: &[RelationMetadata<'_>],
    relation_tables: &[Option<&str>],
    statistics: &dyn SourceStatistics,
    local: Option<&super::LocalFilters>,
) -> Result<crate::join_graph::HeapProbes, uqa_sql::SQLError> {
    let ordinal = |alias| {
        column_owners
            .alias_index(alias)
            .expect("resolved join alias")
    };
    let mut probes = crate::join_graph::HeapProbes {
        selectivity: super::JoinOrderOptimizer::estimate_predicate_selectivity(
            relation_metadata
                .iter()
                .map(RelationMetadata::as_join_relation),
            ordinal(predicate.left_alias),
            ordinal(predicate.right_alias),
            predicate.left_field,
            predicate.right_field,
        ),
        ..Default::default()
    };
    for (endpoint, (alias, field)) in [
        (predicate.left_alias, predicate.left_field),
        (predicate.right_alias, predicate.right_field),
    ]
    .into_iter()
    .enumerate()
    {
        if predicate.lookup_columns[endpoint].is_some() {
            let index = ordinal(alias);
            let table = relation_tables[index].expect("physical join relation");
            let count = relation_metadata[index].cardinality as u64;
            if let Some(heap) = statistics.heap_estimate(table, count, field)? {
                if let Some(local) = local {
                    let input = [predicate.right_alias, predicate.left_alias][endpoint];
                    let other = ordinal(input);
                    let outer = local.estimates[other].expect("physical join input");
                    if local.singleton_inputs & (1_u64 << index) == 0
                        && local.singleton_inputs & (1_u64 << other) != 0
                    {
                        let partner = relation_tables[other].expect("physical join relation");
                        let partner_key = [predicate.right_field, predicate.left_field][endpoint];
                        let single = crate::plan_cost::PlanCost {
                            rows: outer.output_rows,
                            execution: outer.cost,
                            relations: 1,
                            ..Default::default()
                        };
                        probes.merge = crate::plan_cost::merge_path(
                            statistics,
                            (table, field, count),
                            (partner, partner_key),
                            single,
                        )?
                        .map(|path| (endpoint, path.join.execution));
                    }
                    probes.costs[endpoint] = Some(crate::plan_cost::repeated_probe(
                        heap,
                        false,
                        outer.output_rows,
                    ));
                }
                probes.selectivity = probes.selectivity.min(1.0 / (heap.rows as f64).max(1.0));
            }
        }
    }
    Ok(probes)
}

/// A left join preserves its first input. Keep the operands in their SQL
/// positions and compare the existing heap paths without admitting the
/// outer join into the inner-join reordering graph.
pub(super) fn preserved_lookup(
    source: &SourcePlan,
    predicates: &[&ScalarExpr],
    statistics: &dyn SourceStatistics,
    control: &ProductionControl<'_>,
) -> OptimizerResult<Option<uqa_sql::plan::JoinExecutionStrategy>> {
    use uqa_sql::plan::JoinExecutionStrategy;
    let SourcePlan::Join {
        left,
        right,
        kind: uqa_sql::ast::JoinKind::Left,
        on: Some(on),
        using: None,
        natural: false,
        alias: None,
        column_aliases,
        lateral: false,
        ..
    } = source
    else {
        return Ok(None);
    };
    if !column_aliases.is_empty() {
        return Ok(None);
    }
    let atoms = [left.as_ref(), right.as_ref()];
    let Some((relations, tables)) = relation_metadata::<2>(&atoms, statistics) else {
        return Ok(None);
    };
    let owners = ColumnOwners::new(&relations);
    let Some(mut key) = join_predicate(on, &owners) else {
        return Ok(None);
    };
    key.lookup_columns = lookup_columns(&key, &atoms, &owners, statistics, 0);
    let inner = usize::from(key.right_alias == relations[1].alias.as_ref());
    let unique_column = key.lookup_columns[inner];
    let groups = super::local_predicate_groups(&relations, predicates, &owners, control)?;
    // A condition above the nullable input cannot be pushed below the join.
    if groups[0]
        .as_ref()
        .is_none_or(|group| group.len() != predicates.len())
    {
        return Ok(None);
    }
    let Some(local) = heap_inputs(&relations, &tables, &groups, statistics, control)? else {
        return Ok(None);
    };
    let probes = price_probes(&key, &owners, &relations, &tables, statistics, Some(&local))?;
    let [Some(left), Some(right)] = [local.estimates[0], local.estimates[1]] else {
        return Ok(None);
    };
    let outer = left.output_rows;
    let population = right.output_rows;
    let (hash, work) = crate::plan_cost::hash_alternative(
        [outer, population],
        [
            key.lookup_columns[1 - inner].is_some(),
            unique_column.is_some(),
        ],
        outer * population * probes.selectivity,
        probes.selectivity,
        1,
    );
    let inputs = left.cost + right.cost;
    let hashed = inputs + work.execution;
    let index = unique_column
        .zip(probes.costs[inner])
        .map(|(inner_column, probe)| {
            (
                inner_column,
                left.cost + crate::plan_cost::probe_work(outer, population, probe),
            )
        });
    let merge = probes
        .merge
        .filter(|(side, _)| *side == inner)
        .map_or(f64::INFINITY, |(_, cost)| cost);
    if outer <= 1.0 {
        let scanned = inputs
            + crate::plan_cost::nested_scan_work(
                outer,
                population,
                probes.selectivity,
                1,
                unique_column.is_some(),
            );
        if crate::plan_cost::prefer_nested_scan(
            scanned,
            hashed.min(merge),
            index.map_or(f64::INFINITY, |(_, cost)| cost),
        ) {
            return Ok(Some(JoinExecutionStrategy::NestedLoop { unique_column }));
        }
    }
    if let Some(ordered_column) = unique_column {
        if merge < hashed && merge < index.map_or(f64::INFINITY, |(_, cost)| cost) {
            return Ok(Some(JoinExecutionStrategy::Merge { ordered_column }));
        }
    }
    Ok(Some(match index {
        Some((inner_column, cost)) if cost < hashed => {
            JoinExecutionStrategy::IndexNestedLoop { inner_column }
        }
        _ => hash,
    }))
}

/// Recover both bound fields from the same edge as the enumerator. Only
/// the merge parent discounts unread rows, never the physical scan child.
pub(crate) fn priced_merge(
    join: &SourcePlan,
    left_cost: crate::plan_cost::PlanCost,
    statistics: &dyn SourceStatistics,
) -> Result<Option<(crate::plan_cost::PlanCost, crate::plan_cost::PlanCost)>, uqa_sql::SQLError> {
    let SourcePlan::Join {
        left,
        right,
        on: Some(on),
        ..
    } = join
    else {
        return Ok(None);
    };
    let atoms = [left.as_ref(), right.as_ref()];
    let Some((relations, [Some(singleton), Some(ordered)])) =
        relation_metadata::<2>(&atoms, statistics)
    else {
        return Ok(None);
    };
    let owners = ColumnOwners::new(&relations);
    let Some(key) = join_predicate(on, &owners) else {
        return Ok(None);
    };
    let side = usize::from(key.right_alias == relations[1].alias.as_ref());
    let fields = [key.left_field, key.right_field];
    Ok(crate::plan_cost::merge_path(
        statistics,
        (ordered, fields[side], relations[1].cardinality as u64),
        (singleton, fields[1 - side]),
        left_cost,
    )?
    .map(|path| (path.ordered, path.join)))
}

/// Reprice a materialized heap join from the same table declarations and
/// predicate bindings used during enumeration. Prepared plans can outlive a sample.
pub(crate) fn priced_heap_join(
    source: &SourcePlan,
    inputs: [crate::plan_cost::PlanCost; 2],
    statistics: &dyn SourceStatistics,
    control: &ProductionControl<'_>,
) -> Result<Option<crate::plan_cost::PlanCost>, uqa_sql::SQLError> {
    let SourcePlan::Join {
        left,
        right,
        on: Some(on),
        kind,
        strategy,
        ..
    } = source
    else {
        return Ok(None);
    };
    let scan = matches!(
        strategy,
        uqa_sql::plan::JoinExecutionStrategy::NestedLoop { .. }
    );
    let build_left = match strategy.hash_build_left() {
        Some(side) => side,
        None if scan => false,
        None => return Ok(None),
    };
    let atoms = [left.as_ref(), right.as_ref()];
    let Some((metadata, tables)) = relation_metadata::<2>(&atoms, statistics) else {
        return Ok(None);
    };
    for table in tables {
        let Some(table) = table else { return Ok(None) };
        if statistics.heap_columns(table)?.is_none() {
            return Ok(None);
        }
    }
    let owners = ColumnOwners::new(&metadata);
    let mut unique = [false; 2];
    let mut keys = 0;
    let mut selectivity = 1.0;
    let mut supported = true;
    uqa_sql::semantics::visit_filter_parts_with_control(on, control, &mut |part| {
        let Some(mut key) = join_predicate(part, &owners) else {
            supported = false;
            return Ok(());
        };
        key.lookup_columns = lookup_columns(&key, &atoms, &owners, statistics, 0);
        for (slot, alias) in [key.left_alias, key.right_alias].into_iter().enumerate() {
            unique[owners.alias_index(alias).expect("resolved join alias")] |=
                key.lookup_columns[slot].is_some();
        }
        selectivity *=
            price_probes(&key, &owners, &metadata, &tables, statistics, None)?.selectivity;
        keys += 1;
        Ok(())
    })?;
    if !supported || keys == 0 {
        return Ok(None);
    }
    let build = usize::from(!build_left);
    let probe = 1 - build;
    let [left, right] = inputs;
    let work = crate::plan_cost::hash_work(
        inputs[build].rows,
        inputs[probe].rows,
        left.rows * right.rows * selectivity,
        selectivity,
        keys,
        [unique[build], unique[probe]],
    );
    let (startup, execution) = if scan {
        (
            left.startup + right.startup,
            crate::plan_cost::nested_scan_work(left.rows, right.rows, selectivity, keys, unique[1]),
        )
    } else {
        (
            inputs[build].execution + inputs[probe].startup + work.startup,
            work.execution,
        )
    };
    Ok(Some(crate::plan_cost::PlanCost {
        startup,
        execution: left.execution + right.execution + execution,
        relations: left.relations + right.relations,
        rows: match kind {
            uqa_sql::ast::JoinKind::Left => work.rows.max(left.rows),
            uqa_sql::ast::JoinKind::Right => work.rows.max(right.rows),
            uqa_sql::ast::JoinKind::Full => work.rows.max(left.rows.max(right.rows)),
            _ => work.rows,
        },
    }))
}

fn lookup_columns(
    predicate: &crate::join_order::JoinPredicateRef<'_>,
    atoms: &[&SourcePlan],
    column_owners: &ColumnOwners<'_>,
    statistics: &dyn SourceStatistics,
    retrieval_sources: u64,
) -> [Option<u16>; 2] {
    let column = |alias: &str, field: &str| {
        let index = column_owners.alias_index(alias)?;
        let SourcePlan::Table {
            name,
            executable_query: None,
            bound_columns: None,
            column_aliases,
            ..
        } = atoms[index]
        else {
            return None;
        };
        if !column_aliases.is_empty() {
            return None;
        }
        let column = statistics.lookup_column(name, field)?;
        let can_probe = column.unique && retrieval_sources & (1_u64 << index) == 0;
        Some((column.domain, can_probe.then_some(column.position)))
    };
    match (
        column(predicate.left_alias, predicate.left_field),
        column(predicate.right_alias, predicate.right_field),
    ) {
        (Some((left_domain, left)), Some((right_domain, right))) if left_domain == right_domain => {
            [left, right]
        }
        _ => [None; 2],
    }
}

fn relation_metadata<'a, const N: usize>(
    atoms: &[&'a SourcePlan],
    statistics: &dyn SourceStatistics,
) -> Option<([RelationMetadata<'a>; N], [Option<&'a str>; N])> {
    let mut relation_storage: [RelationMetadata<'_>; N] =
        std::array::from_fn(|_| RelationMetadata::default());
    let relations = &mut relation_storage[..atoms.len()];
    let mut relation_tables = [None; N];
    for (source_id, atom) in atoms.iter().enumerate() {
        let (qualifier, cardinality, column_stats, access_cost, paradigm) = match atom {
            SourcePlan::RetainedRows(_) => return None,
            SourcePlan::Table {
                name,
                qualifier,
                alias,
                ..
            } => {
                let qualifier = alias.as_deref().unwrap_or(qualifier);
                relation_tables[source_id] = Some(name.as_str());
                let relation_stats = statistics.relation_statistics(name);
                let cardinality = relation_stats
                    .as_ref()
                    .map_or(DEFAULT_JOIN_CARDINALITY, |stats| stats.row_count)
                    as f64;
                let column_stats = relation_stats
                    .map_or_else(crate::ColumnStatistics::default, |stats| stats.columns);
                let access_cost = crate::CostEstimator::default()
                    .estimate_unary(crate::OperatorKind::TableScan, cardinality)
                    .total();
                (
                    qualifier,
                    cardinality,
                    column_stats,
                    access_cost,
                    crate::AccessParadigm::Relational,
                )
            }
            SourcePlan::Function { .. } => {
                let Some(estimate) = statistics.source_access_estimate(atom) else {
                    return None;
                };
                (
                    atom.visible_qualifier()
                        .expect("a function source always has a visible qualifier"),
                    estimate.output_rows,
                    crate::ColumnStatistics::default(),
                    estimate.cost,
                    estimate.paradigm,
                )
            }
            SourcePlan::Join { .. }
            | SourcePlan::Values { .. }
            | SourcePlan::FunctionGroup { .. }
            | SourcePlan::Subquery { .. } => return None,
        };
        if qualifier.is_empty()
            || relations[..source_id]
                .iter()
                .any(|relation| relation.alias == qualifier)
        {
            return None;
        }
        relations[source_id] = RelationMetadata {
            alias: qualifier.into(),
            cardinality,
            column_stats,
            access_cost,
            paradigm,
        };
    }
    Some((relation_storage, relation_tables))
}
