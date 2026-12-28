//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Adaptive streaming/hash aggregation with compact partial-state spill.

use crate::aggregation::value_retained_bytes;
use crate::RowSchemaExecution;
mod finish;
mod merge_keys;
mod packed;
mod projected;

use std::collections::HashMap;

use smallvec::SmallVec;
use uqa_sql::ast::ColumnType;

use super::{
    analysis::GroupingPlan, instantiate_aggregate_accumulators, AggregateAccumulator,
    AggregateAccumulatorTemplate, AggregateStatePlan, PlanSubqueryArena, QueryExpressionContext,
    SQLError, SQLParam, ScalarEvalContext, ScalarExpr, SpillBuffer, Value,
};
#[cfg(test)]
use crate::hash_canonical_row;
use crate::{Batch, RowSchema};

const GROUP_ENTRY_OVERHEAD_BYTES: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverflowStrategy {
    SpillMergeablePartials,
    AbandonForReplay,
}

struct GroupState {
    accumulators: Vec<AggregateAccumulator>,
    retained_bytes: usize,
}

struct GroupEntry {
    key: Vec<Value>,
    state: GroupState,
}

type GroupIndexBucket = SmallVec<[usize; 1]>;
type GroupIndex = HashMap<u64, GroupIndexBucket, ahash::RandomState>;

/// A packed key identifies a group exactly. A hash can identify several groups.
enum GroupLookup {
    Packed(u64),
    Hash(u64),
}

#[derive(Default)]
struct GroupIndexes {
    packed: packed::PackedGroups,
    hashed: GroupIndex,
}

impl GroupIndexes {
    fn insert(&mut self, lookup: GroupLookup, index: usize) {
        match lookup {
            GroupLookup::Packed(key) => {
                self.packed.insert(key, index);
            }
            GroupLookup::Hash(hash) => self.hashed.entry(hash).or_default().push(index),
        }
    }

    fn clear(&mut self) {
        self.packed.clear();
        self.hashed.clear();
    }
}

enum GroupInput {
    Columns {
        columns: Vec<super::projected::ProjectedGroupColumn>,
        text_pair: Option<super::projected::TextPair>,
    },
    Expressions(crate::scalar::PreparedExpressions<Vec<ScalarExpr>>),
}

impl GroupInput {
    fn columns(&self) -> Option<&[super::projected::ProjectedGroupColumn]> {
        match self {
            Self::Columns { columns, .. } => Some(columns),
            Self::Expressions(_) => None,
        }
    }
}

pub(super) struct AdaptiveAggregateSet {
    group_by: Vec<ScalarExpr>,
    subqueries: std::sync::Arc<[uqa_sql::plan::QueryPlan]>,
    key_scratch: Vec<Value>,
    group_types: Vec<crate::relational::SortKeyType>,
    group_input: GroupInput,
    aggregate_targets: crate::scalar::PreparedExpressions<Vec<ScalarExpr>>,
    accumulator_templates: Vec<AggregateAccumulatorTemplate>,
    output_plan: super::output::AggregateOutputPlan,
    state_budget: usize,
    spill_budget: usize,
    accumulator_budget: usize,
    groups: Vec<GroupEntry>,
    indexes: GroupIndexes,
    retained_bytes: usize,
    partials: Option<SpillBuffer>,
    partial_relation: uqa_sql::ast::InternalRelationId,
    variable_state: bool,
    projected_aggregate_plans: super::projected_input::ProjectedAggregatePlans,
    overflow_strategy: OverflowStrategy,
    abandoned: bool,
    order_group_values: bool,
}

impl AdaptiveAggregateSet {
    pub(super) fn close(&mut self) -> Result<(), SQLError> {
        let mut result = Ok(());
        for entry in &mut self.groups {
            result = super::state::with_cleanup(
                result,
                super::state::close_accumulators(&mut entry.state.accumulators),
            );
        }
        result
    }

    pub(super) fn new(
        context: &dyn QueryExpressionContext,
        plan: GroupingPlan,
        work_mem_bytes: usize,
        input_schema: &RowSchema,
        params: &[SQLParam],
        outer: Option<&super::AggregateOuterRow>,
    ) -> Result<Self, SQLError> {
        let GroupingPlan {
            statement,
            relaxed,
            targets: aggregate_targets,
            templates: accumulator_templates,
        } = plan;
        let output_plan = super::output::AggregateOutputPlan::compile(
            context,
            &statement,
            &aggregate_targets,
            relaxed,
            input_schema,
            params,
            outer,
        )?;
        let target_count = aggregate_targets.len().max(1);
        let state_budget = work_mem_bytes
            .saturating_mul(2)
            .checked_div(3)
            .unwrap_or(0)
            .max(1);
        let spill_budget = (work_mem_bytes / 3).max(1);
        let accumulator_budget = (state_budget / target_count / 2).max(1);
        let variable_state = aggregate_targets
            .iter()
            .zip(&accumulator_templates)
            .try_fold(false, |variable, (target, template)| {
                aggregate_target_has_variable_state(context, target, template, input_schema, params)
                    .map(|target_variable| variable || target_variable)
            })?;
        let group_types =
            super::analysis::group_key_types(&statement.group_by, input_schema, params, context)?;
        let projected_group_columns = super::projected::ProjectedGroupColumn::compile(
            &statement.group_by,
            input_schema,
            &group_types,
        );
        let projected_aggregate_plans = super::projected_input::ProjectedAggregatePlans::compile(
            &accumulator_templates,
            &aggregate_targets,
            input_schema,
        );
        let order_group_values = group_types_support_ordering(&group_types, context)?;
        Ok(Self {
            group_types,
            group_input: match projected_group_columns {
                Some(columns) => GroupInput::Columns {
                    text_pair: super::projected::TextPair::compile(&columns),
                    columns,
                },
                None => GroupInput::Expressions(crate::scalar::PreparedExpressions::scalars(
                    statement
                        .group_by
                        .iter()
                        .map(|expression| {
                            crate::bind_type_introspection_with_resolver(
                                expression.clone(),
                                input_schema,
                                params,
                                context,
                            )
                        })
                        .collect(),
                )),
            },
            group_by: statement.group_by,
            subqueries: statement.subqueries.into(),
            key_scratch: Vec::new(),
            aggregate_targets: crate::scalar::PreparedExpressions::scalars(aggregate_targets),
            accumulator_templates,
            output_plan,
            state_budget,
            spill_budget,
            accumulator_budget,
            groups: Vec::new(),
            indexes: GroupIndexes::default(),
            retained_bytes: 0,
            partials: None,
            partial_relation: uqa_sql::ast::InternalRelationId::allocate(),
            variable_state,
            projected_aggregate_plans,
            overflow_strategy: OverflowStrategy::SpillMergeablePartials,
            abandoned: false,
            order_group_values,
        })
    }

    /// Try hash aggregation for a non-mergeable DISTINCT state while the raw
    /// input is retained by the executor. If the hash state reaches its own
    /// budget, the executor drops it and replays the bounded input through the
    /// canonical sort aggregate.
    pub(super) fn new_optimistic(
        context: &dyn QueryExpressionContext,
        plan: GroupingPlan,
        state_budget: usize,
        output_budget: usize,
        input_schema: &RowSchema,
        params: &[SQLParam],
        outer: Option<&super::AggregateOuterRow>,
    ) -> Result<Self, SQLError> {
        let mut set = Self::new(context, plan, state_budget, input_schema, params, outer)?;
        set.state_budget = state_budget.max(1);
        set.spill_budget = output_budget.max(1);
        set.accumulator_budget = (set.state_budget / set.aggregate_targets.len().max(1) / 2).max(1);
        set.variable_state = true;
        set.overflow_strategy = OverflowStrategy::AbandonForReplay;
        Ok(set)
    }

    pub(super) fn is_abandoned(&self) -> bool {
        self.abandoned
    }

    pub(super) fn is_global(&self) -> bool {
        self.group_by.is_empty()
    }

    pub(super) fn statement_subqueries_are_empty(&self) -> bool {
        self.subqueries.is_empty()
    }

    pub(super) fn supports_storage_borrowed_rows(&self) -> bool {
        self.subqueries.is_empty()
            && self.group_input.columns().is_some()
            && self.projected_aggregate_plans.all_direct()
    }

    pub(super) fn consume(
        &mut self,
        context: &dyn QueryExpressionContext,
        batch: &Batch,
        params: &[SQLParam],
    ) -> Result<(), SQLError> {
        if self.abandoned {
            return Ok(());
        }
        let hook = context;
        let subqueries = std::sync::Arc::clone(&self.subqueries);
        let subquery_arena = PlanSubqueryArena::new(&subqueries, Some(hook));
        for row in &batch.rows {
            let view = batch.schema.view(row);
            let context = ScalarEvalContext::from_row_lookup(&view, params)
                .with_row_schema(&batch.schema)
                .with_function_hook(hook)
                .with_subquery_runner(&subquery_arena)
                .with_physical_outer_row(&batch.schema, row);
            let Some(index) =
                self.group_for_row(&view, uqa_sql::expr::EngineHook::enum_labels(hook), || {
                    context
                })?
            else {
                break;
            };
            if self
                .group_input
                .columns()
                .is_some_and(|columns| !columns.is_empty())
            {
                self.observe_projected(index, &view, &context)?;
            } else {
                super::sort_fallback::observe_targets(
                    &mut self.groups[index].state.accumulators,
                    &self.aggregate_targets,
                    &context.with_function_states(self.aggregate_targets.calls()),
                )?;
            }
            self.finish_observation(index)?;
            if self.abandoned {
                break;
            }
        }
        Ok(())
    }

    fn evaluated_group_index(
        &mut self,
        enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
    ) -> Result<Option<usize>, SQLError> {
        let hash = self.group_hash(&self.key_scratch, enums)?;
        if let Some(index) = matching_group_index(
            &self.indexes.hashed,
            &self.groups,
            hash,
            &self.key_scratch,
            &self.group_types,
            enums,
        )? {
            self.key_scratch.clear();
            return Ok(Some(index));
        }
        let key = std::mem::take(&mut self.key_scratch);
        self.insert_group(key, GroupLookup::Hash(hash))
    }

    fn finish_observation(&mut self, index: usize) -> Result<(), SQLError> {
        if self.variable_state {
            let entry = &mut self.groups[index];
            let updated = estimate_group_bytes(&entry.key, &entry.state.accumulators);
            self.retained_bytes = self
                .retained_bytes
                .checked_sub(entry.state.retained_bytes)
                .and_then(|bytes| bytes.checked_add(updated))
                .ok_or_else(|| SQLError::Internal("aggregate state size overflow".into()))?;
            entry.state.retained_bytes = updated;
        }
        self.handle_state_overflow()
    }

    fn group_hash(
        &self,
        key: &[Value],
        enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
    ) -> Result<u64, SQLError> {
        crate::distinct::hash_collated_row_with_catalog(
            self.indexes.hashed.hasher(),
            key.iter()
                .zip(&self.group_types)
                .map(|(value, ty)| (Some(value), ty.ty.as_ref(), ty.encoding_collation())),
            enums,
        )
        .map_err(super::sort_fallback::exec_to_sql_error)
    }

    fn insert_group(
        &mut self,
        key: Vec<Value>,
        lookup: GroupLookup,
    ) -> Result<Option<usize>, SQLError> {
        if self.abandoned {
            return Ok(None);
        }
        let mut accumulators = instantiate_aggregate_accumulators(
            &self.accumulator_templates,
            self.accumulator_budget,
        )?;
        let group_bytes = estimate_group_bytes(&key, &accumulators);
        if !self.group_by.is_empty()
            && self
                .retained_bytes
                .checked_add(group_bytes)
                .is_none_or(|bytes| bytes > self.state_budget)
        {
            match self.overflow_strategy {
                OverflowStrategy::SpillMergeablePartials if !self.groups.is_empty() => {
                    self.flush_partial_groups()?;
                }
                OverflowStrategy::SpillMergeablePartials => {}
                OverflowStrategy::AbandonForReplay => {
                    self.abandon();
                    return Ok(None);
                }
            }
        }
        let Some(retained_bytes) = self.retained_bytes.checked_add(group_bytes) else {
            return super::state::with_cleanup(
                Err(SQLError::Internal("aggregate state size overflow".into())),
                super::state::close_accumulators(&mut accumulators),
            );
        };
        self.retained_bytes = retained_bytes;
        let index = self.groups.len();
        self.groups.push(GroupEntry {
            key,
            state: GroupState {
                accumulators,
                retained_bytes: group_bytes,
            },
        });
        self.indexes.insert(lookup, index);
        Ok(Some(index))
    }

    fn ungrouped_index(&mut self) -> Result<Option<usize>, SQLError> {
        match self.groups.len() {
            0 => {
                let hash = self.group_hash(&[], None)?;
                self.insert_group(Vec::new(), GroupLookup::Hash(hash))
            }
            1 => Ok(Some(0)),
            _ => Err(SQLError::Internal(
                "ungrouped aggregate retained more than one group".into(),
            )),
        }
    }

    fn handle_state_overflow(&mut self) -> Result<(), SQLError> {
        if self.group_by.is_empty() || self.retained_bytes <= self.state_budget {
            return Ok(());
        }
        match self.overflow_strategy {
            OverflowStrategy::SpillMergeablePartials => self.flush_partial_groups(),
            OverflowStrategy::AbandonForReplay => {
                self.abandon();
                Ok(())
            }
        }
    }

    fn abandon(&mut self) {
        self.groups.clear();
        self.indexes.clear();
        self.partials = None;
        self.retained_bytes = 0;
        self.abandoned = true;
    }

    fn flush_partial_groups(&mut self) -> Result<(), SQLError> {
        if self.groups.is_empty() {
            return Ok(());
        }
        let schema = super::partial_state::partial_schema(self.partial_relation, &self.group_types);
        let partials = self
            .partials
            .get_or_insert_with(|| SpillBuffer::new(self.spill_budget));
        let mut pending = Vec::with_capacity(crate::batch::DEFAULT_BATCH_SIZE);
        let mut groups = std::mem::take(&mut self.groups);
        self.indexes.clear();
        for entry in groups.drain(..) {
            pending.push(super::partial_state::encode_partial_group(
                entry.key,
                entry.state.accumulators,
            ));
            if pending.len() == crate::batch::DEFAULT_BATCH_SIZE {
                partials
                    .push(Batch::from_physical_rows(
                        schema.clone(),
                        std::mem::take(&mut pending),
                    ))
                    .map_err(super::sort_fallback::exec_to_sql_error)?;
                pending = Vec::with_capacity(crate::batch::DEFAULT_BATCH_SIZE);
            }
        }
        self.groups = groups;
        if !pending.is_empty() {
            partials
                .push(Batch::from_physical_rows(schema, pending))
                .map_err(super::sort_fallback::exec_to_sql_error)?;
        }
        self.retained_bytes = 0;
        Ok(())
    }
}

fn group_types_support_ordering(
    types: &[crate::relational::SortKeyType],
    context: &dyn QueryExpressionContext,
) -> Result<bool, SQLError> {
    types.iter().try_fold(true, |available, ty| {
        Ok(available
            && ty
                .ty
                .as_ref()
                .map(|ty| uqa_sql::type_resolution::type_supports_ordering(ty, context))
                .transpose()?
                .unwrap_or(true))
    })
}

fn matching_group_index(
    index: &GroupIndex,
    groups: &[GroupEntry],
    hash: u64,
    key: &[Value],
    types: &[crate::relational::SortKeyType],
    enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
) -> Result<Option<usize>, SQLError> {
    let Some(bucket) = index.get(&hash) else {
        return Ok(None);
    };
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    for group in bucket {
        if crate::relational::equal_bound_sort_key_values(
            &groups[*group].key,
            key,
            types,
            &control,
            enums,
        )
        .map_err(super::sort_fallback::exec_to_sql_error)?
        {
            return Ok(Some(*group));
        }
    }
    Ok(None)
}

fn aggregate_target_has_variable_state(
    context: &dyn QueryExpressionContext,
    target: &ScalarExpr,
    template: &AggregateAccumulatorTemplate,
    input_schema: &RowSchema,
    params: &[SQLParam],
) -> Result<bool, SQLError> {
    let Some(plan) = template.state_plan() else {
        return Ok(true);
    };
    let ScalarExpr::Func {
        args,
        distinct,
        order_by,
        ..
    } = target
    else {
        return Ok(true);
    };
    if *distinct || !order_by.is_empty() {
        return Ok(true);
    }
    match plan {
        AggregateStatePlan::Count | AggregateStatePlan::BoolAnd | AggregateStatePlan::BoolOr => {
            Ok(false)
        }
        AggregateStatePlan::Sum | AggregateStatePlan::SumReal => {
            let Some(argument) = args.first() else {
                return Ok(true);
            };
            let input_type =
                crate::scalar_type_with_resolver(argument, input_schema, params, context)?;
            Ok(!input_type.as_ref().is_some_and(fixed_width_sum_type))
        }
        AggregateStatePlan::Generic
        | AggregateStatePlan::Min
        | AggregateStatePlan::Max
        | AggregateStatePlan::Buffered
        | AggregateStatePlan::StringAgg
        | AggregateStatePlan::BufferedWithNulls
        | AggregateStatePlan::BufferedArrays
        | AggregateStatePlan::Statistics => Ok(true),
    }
}

fn fixed_width_sum_type(ty: &ColumnType) -> bool {
    match ty {
        ColumnType::SmallInteger
        | ColumnType::Integer
        | ColumnType::BigInteger
        | ColumnType::Oid
        | ColumnType::Xid
        | ColumnType::Real
        | ColumnType::DoublePrecision => true,
        ColumnType::Domain { base, .. } => fixed_width_sum_type(base),
        _ => false,
    }
}

fn estimate_group_bytes(key: &[Value], accumulators: &[AggregateAccumulator]) -> usize {
    key.iter()
        .map(value_retained_bytes)
        .chain(
            accumulators
                .iter()
                .map(AggregateAccumulator::retained_bytes),
        )
        .fold(GROUP_ENTRY_OVERHEAD_BYTES, usize::saturating_add)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::DecimalValue;

    fn aggregate(sql: &str, budget: usize) -> AdaptiveAggregateSet {
        aggregate_with_schema(sql, budget, &RowSchema::default())
    }

    fn aggregate_with_schema(sql: &str, budget: usize, schema: &RowSchema) -> AdaptiveAggregateSet {
        use uqa_sql::plan::{RelationalPlan, UnifiedPlan};
        let UnifiedPlan::Query(query) =
            UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0))
        else {
            panic!("expected a query");
        };
        let RelationalPlan::QueryBlock(block) = query.root else {
            panic!("expected a query block")
        };
        let services = &crate::query::relational::values::test_support::Services;
        let plan = GroupingPlan::compile(services, *block, false, schema, &[]).unwrap();
        AdaptiveAggregateSet::new(services, plan, budget, schema, &[], None).unwrap()
    }

    #[test]
    fn only_scalar_counts_without_per_row_inputs_accept_cardinality() {
        let mut counts = aggregate("SELECT count(*), pg_catalog.count(*) + 1 FROM t", 1024);
        assert!(counts.accepts_cardinality());
        counts.consume_cardinality(0).unwrap();
        counts.consume_cardinality(7).unwrap();
        counts.consume_cardinality(3).unwrap();
        assert_eq!(counts.groups.len(), 1);
        let states = &counts.groups[0].state.accumulators;
        assert!(!states.is_empty());
        assert!(states.iter().all(|state| state.count() == 10));
        let schema = RowSchema::with_types(vec!["a".into()], vec![Some(ColumnType::Integer)]);
        for query in [
            "SELECT count(a) FROM t",
            "SELECT count(*) FILTER (WHERE a > 1) FROM t",
            "SELECT count(*) FROM t GROUP BY a",
            "SELECT count(*), sum(a) FROM t",
        ] {
            let set = aggregate_with_schema(query, 1024, &schema);
            assert!(!set.accepts_cardinality(), "{query}");
        }
    }

    #[test]
    fn stored_and_expanded_text_have_one_group_in_either_order() {
        let schema = RowSchema::with_types(
            vec!["a".into(), "b".into()],
            vec![Some(ColumnType::Text), Some(ColumnType::Text)],
        );
        let services = &crate::query::relational::values::test_support::Services;
        for (a, b) in [("abc", "é"), ("", "x"), ("wide", "é")] {
            let stored = [
                crate::distinct::text_datum(a),
                crate::distinct::text_datum(b),
            ];
            let expanded = [Value::Str(a.into()), Value::Str(b.into())];
            for rows in [[&stored, &expanded], [&expanded, &stored]] {
                let mut set =
                    aggregate_with_schema("SELECT count(*) FROM t GROUP BY a, b", 1 << 20, &schema);
                for [first, second] in rows {
                    let fields = [first, second];
                    let row = crate::ProjectedRow::from_fields(&schema, &fields);
                    set.consume_projected_row(services, &row, &[]).unwrap();
                }
                assert_eq!(set.groups.len(), 1, "{a:?} {b:?} {rows:?}");
                set.close().unwrap();
            }
        }
        let mut set =
            aggregate_with_schema("SELECT count(*) FROM t GROUP BY a, b", 1 << 20, &schema);
        let Value::Datum(source) = crate::distinct::text_datum("bad") else {
            unreachable!()
        };
        let invalid = Value::Datum(source.field(source.type_oid(), u32::MAX));
        let fields = [&Value::Null, &invalid];
        let row = crate::ProjectedRow::from_fields(&schema, &fields);
        let error = set.consume_projected_row(services, &row, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("XX001"));
        assert!(set.groups.is_empty());
        set.close().unwrap();
    }

    #[test]
    fn packed_and_hashed_groups_use_disjoint_indexes_until_spill() {
        let schema = RowSchema::with_types(
            vec!["a".into(), "b".into()],
            vec![Some(ColumnType::Text), Some(ColumnType::Text)],
        );
        let mut set =
            aggregate_with_schema("SELECT count(*) FROM t GROUP BY b, a", 1 << 20, &schema);
        let services = &crate::query::relational::values::test_support::Services;
        let inputs = [
            [Value::Str("abc".into()), Value::Str("é".into())],
            [Value::Null, Value::Str(String::new())],
            [Value::Str(String::new()), Value::Null],
            [Value::Str("abcd".into()), Value::Str("é".into())],
            [Value::Str("abc".into()), Value::Str("🙂".into())],
        ];
        for _ in 0..2 {
            for [a, b] in &inputs {
                let fields = [a, b];
                let row = crate::ProjectedRow::from_fields(&schema, &fields);
                set.consume_projected_row(services, &row, &[]).unwrap();
            }
        }
        let batch = Batch::from_physical_rows(
            schema.clone(),
            inputs
                .iter()
                .map(|values| crate::PhysicalRow::from_values(values.to_vec()))
                .collect(),
        );
        set.consume(services, &batch, &[]).unwrap();
        assert_eq!(set.groups.len(), inputs.len());
        for (group, [a, b]) in set.groups.iter().zip(&inputs) {
            assert_eq!(group.key, [b.clone(), a.clone()]);
        }
        assert_eq!(set.indexes.packed.len(), 3);
        assert_eq!(
            set.indexes
                .hashed
                .values()
                .map(smallvec::SmallVec::len)
                .sum::<usize>(),
            2
        );
        set.flush_partial_groups().unwrap();
        assert_eq!(set.indexes.packed.len(), 0);
        assert!(set.indexes.hashed.is_empty());
        set.consume(services, &batch, &[]).unwrap();
        assert_eq!(set.groups.len(), inputs.len());
        set.close().unwrap();
    }

    #[test]
    fn projected_transitions_keep_their_group_when_a_wide_key_interrupts_the_prefix() {
        let schema = RowSchema::with_types(
            vec!["a".into(), "b".into(), "v".into()],
            vec![
                Some(ColumnType::Text),
                Some(ColumnType::Text),
                Some(ColumnType::BigInteger),
            ],
        );
        let services = &crate::query::relational::values::test_support::Services;
        let mut set = aggregate_with_schema(
            "SELECT count(*), count(v), sum(v) FROM t GROUP BY a, b",
            1 << 20,
            &schema,
        );
        assert!(set.projected_aggregate_plans.all_direct());
        let keys = ["", "a", "a long value", "b", "é"].map(|text| Value::Str(text.into()));
        let second = Value::Str("x".into());
        for _ in 0..2 {
            for (slot, first) in keys.iter().enumerate() {
                let offset = i64::try_from(slot).unwrap();
                for value in [Value::Int(i64::MAX), Value::Null, Value::Int(offset)] {
                    let fields = [first, &second, &value];
                    let row = crate::ProjectedRow::from_fields(&schema, &fields);
                    set.consume_projected_row(services, &row, &[]).unwrap();
                }
            }
            assert_eq!(set.groups.len(), keys.len());
            for (slot, group) in set.groups.iter().enumerate() {
                assert_eq!(group.key[0], keys[slot]);
                let states = &group.state.accumulators;
                assert_eq!(states[0].count(), 3);
                assert_eq!(states[1].count(), 2);
                assert_eq!(states[2].count(), 2);
                assert_eq!(
                    states[2].sum().integer_sum,
                    i128::from(i64::MAX) + i128::try_from(slot).unwrap()
                );
            }
            set.flush_partial_groups().unwrap();
        }
        set.close().unwrap();
    }

    #[test]
    fn evaluated_keys_reuse_their_slots_and_new_groups_take_key_ownership() {
        let mut set = aggregate("SELECT count(*) GROUP BY true", 1 << 20);
        let row = crate::OwnedPhysicalRow::new(
            RowSchema::default(),
            crate::PhysicalRow::from_values(Vec::new()),
        );
        let context = ScalarEvalContext::from_row_lookup(&row, &[]).with_row_schema(&row.schema);
        let key = vec![Value::Bool(true)];
        let pointer = key.as_ptr();
        let hash = set.group_hash(&key, None).unwrap();
        assert_eq!(
            set.insert_group(key, GroupLookup::Hash(hash)).unwrap(),
            Some(0)
        );
        assert_eq!(set.groups[0].key.as_ptr(), pointer);
        let select = |set: &mut AdaptiveAggregateSet| set.group_for_row(&row, None, || context);
        assert_eq!(select(&mut set).unwrap(), Some(0));
        let slots = set.key_scratch.as_ptr();
        assert!(set.key_scratch.capacity() >= 1);
        let allocations = allocation_counter::measure(|| {
            for _ in 0..10_000 {
                assert_eq!(select(&mut set).unwrap(), Some(0));
            }
        });
        assert_eq!(set.key_scratch.as_ptr(), slots);
        assert_eq!(allocations.count_total, 0);
    }

    #[test]
    fn batches_reuse_subquery_plans_without_allocating() {
        let mut set = aggregate("SELECT count(*) HAVING (SELECT 1) = 1", 1 << 20);
        assert_eq!(set.subqueries.len(), 1);
        let empty = Batch::from_physical_rows(RowSchema::default(), Vec::new());
        let allocations = allocation_counter::measure(|| {
            for _ in 0..10_000 {
                set.consume(
                    &crate::query::relational::values::test_support::Services,
                    &empty,
                    &[],
                )
                .unwrap();
            }
        });
        assert_eq!(allocations.count_total, 0);
    }

    #[test]
    fn datum_hash_buckets_compare_decoded_sql_values() {
        let old = Value::Record(
            vec![(
                "a".into(),
                Value::Datum(uqa_core::DatumValue::new(
                    17,
                    0,
                    vec![13, b'h', b'e', b'l', b'l', b'o'],
                )),
            )]
            .into(),
        );
        let fresh = Value::Record(vec![("a".into(), Value::Bytes(b"hello".to_vec()))].into());
        let mut index = GroupIndex::with_hasher(ahash::RandomState::new());
        let hash = hash_canonical_row(index.hasher(), [Some(&old)].into_iter()).unwrap();
        assert_eq!(
            hash,
            hash_canonical_row(index.hasher(), [Some(&fresh)].into_iter()).unwrap()
        );
        index.insert(hash, SmallVec::from_slice(&[0]));
        let groups = vec![GroupEntry {
            key: vec![old],
            state: GroupState {
                accumulators: Vec::new(),
                retained_bytes: 0,
            },
        }];
        assert_eq!(
            matching_group_index(&index, &groups, hash, &[fresh], &[], None).unwrap(),
            Some(0)
        );
    }

    #[test]
    fn row_group_accounting_includes_the_header_and_descriptor_capacity() {
        let mut fields = Vec::with_capacity(64);
        fields.push(uqa_core::RecordFieldType {
            collation_oid: None,
            oid: 23,
            type_modifier: -1,
        });
        // Immutable descriptors discard the temporary vector's spare slots.
        let descriptor_bytes = fields.len() * std::mem::size_of::<uqa_core::RecordFieldType>();
        let row = Value::Row(uqa_core::RowValue::typed(vec![Value::Null], fields).unwrap());
        let untyped = Value::Row(vec![Value::Null].into());
        assert_eq!(
            value_retained_bytes(&row),
            value_retained_bytes(&untyped) + descriptor_bytes,
        );
        assert_eq!(
            value_retained_bytes(&Value::Row(Vec::new().into())),
            std::mem::size_of::<Value>() + uqa_core::RowValue::retained_header_bytes(),
        );
    }

    #[test]
    fn exact_decimal_aggregate_allocations_are_charged_to_group_state() {
        assert!(DecimalValue::from_i64(1).retained_bytes() >= std::mem::size_of::<usize>());
        let value = DecimalValue::parse("1e20000").unwrap();
        let mut statistics = AggregateAccumulator::builtin("var_pop");
        let empty_statistics = estimate_group_bytes(&[], std::slice::from_ref(&statistics));
        statistics.observe(&Value::Decimal(value.clone())).unwrap();
        assert!(
            estimate_group_bytes(&[], std::slice::from_ref(&statistics))
                > empty_statistics.saturating_add(4_000)
        );

        let mut sum = AggregateAccumulator::builtin("sum");
        let empty_sum = estimate_group_bytes(&[], std::slice::from_ref(&sum));
        sum.observe(&Value::Decimal(value.clone())).unwrap();
        assert!(
            estimate_group_bytes(&[], std::slice::from_ref(&sum)) > empty_sum.saturating_add(4_000)
        );

        assert!(value_retained_bytes(&Value::Decimal(value)) > std::mem::size_of::<Value>());
        assert!(fixed_width_sum_type(&ColumnType::BigInteger));
        assert!(fixed_width_sum_type(&ColumnType::DoublePrecision));
        assert!(!fixed_width_sum_type(&ColumnType::Numeric {
            precision: None,
            scale: None,
        }));
    }
}
