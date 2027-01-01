//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical relational join operators.

use crate::RowSchemaExecution;
mod canonical_index;
mod direct_index;
mod iteration;
pub(crate) mod merge;
mod nested_loop;
mod output;
use output::JoinOutput;
pub(crate) mod presence;
mod production;
mod row_store;
use iteration::HashJoinState;

use uqa_core::memory::{Produced, ProductionControl};
use uqa_sql::ast::JoinKind;
use uqa_sql::expr::truthy;
use uqa_sql::ResultRow;

use crate::distinct::{
    encode_evaluated_join_key, encode_typed_non_null_key, EncodedKey, JoinKeyContext,
};
use crate::{
    Batch, ExecError, ExecResult, PhysicalOperator, PhysicalRow, ProjectedPredicate, RowSchema,
    ScalarExpr, SharedExpressionEvaluator,
};

use crate::spill::MatchFlags;
pub(crate) use canonical_index::HybridHashIndex;
use canonical_index::MemoryMatchSummary;
use direct_index::{positional_key_hash, DirectHashIndex, DirectMatches};
pub(crate) use production::simple_key_positions;
pub(crate) use row_store::HybridRowStore;

pub use nested_loop::NestedLoopJoin;

const DEFAULT_JOIN_WORK_MEM_BYTES: usize = 64 * 1024 * 1024;

/// A preserved build side cannot be skipped when its probe is empty.
/// A planned probe asks only for the first tuple before the hash build.
/// Unbounded operators without a planned order retain their batch contract.
#[derive(Clone, Copy)]
enum ProbeStart {
    AfterBuild,
    FirstRow,
    FirstBatch,
}

impl ProbeStart {
    fn for_join(kind: JoinKind, build_left: bool, planned: bool) -> Self {
        if matches!(
            kind.probe_kind(build_left),
            JoinKind::Right | JoinKind::Full
        ) {
            Self::AfterBuild
        } else if planned {
            Self::FirstRow
        } else if build_left {
            Self::AfterBuild
        } else {
            Self::FirstBatch
        }
    }
}

/// Equality join backed by a canonical SQL-key hash table. SQL NULL keys never
/// match. An optional residual predicate is evaluated on hash candidates
/// before either side is marked matched, preserving mixed equijoin/non-equality
/// `ON` semantics for every outer-join shape.
pub struct HashJoin<'a> {
    left: Box<dyn PhysicalOperator + 'a>,
    right: Box<dyn PhysicalOperator + 'a>,
    kind: JoinKind,
    left_keys: crate::scalar::PreparedExpressions<Produced<Vec<ScalarExpr>>>,
    right_keys: crate::scalar::PreparedExpressions<Produced<Vec<ScalarExpr>>>,
    left_key_types: Vec<Option<uqa_sql::ColumnType>>,
    right_key_types: Vec<Option<uqa_sql::ColumnType>>,
    key_collations: Option<Produced<Vec<Option<u32>>>>,
    resources: uqa_core::memory::OwnedProductionControl,
    left_key_positions: Option<Produced<Vec<usize>>>,
    right_key_positions: Option<Produced<Vec<usize>>>,
    predicate: Option<crate::scalar::PreparedExpressions<Produced<ScalarExpr>>>,
    prepared_predicate: Option<ProjectedPredicate>,
    evaluator: SharedExpressionEvaluator<'a>,
    left_nulls: PhysicalRow,
    right_nulls: PhysicalRow,
    schema: RowSchema,
    estimated_cardinality: Option<u64>,
    build_left: bool,
    build_observation: Option<(&'a crate::query::diagnostics::QueryDiagnostics, usize)>,
    work_mem_bytes: usize,
    output: JoinOutput,
    streaming_unique: Option<UniqueHashJoinState>,
    streaming: Option<HashJoinState>,
    probe_pending: crate::physical::demand::PendingRows,
    initialized: bool,
    probe_start: ProbeStart,
    right_input_spilled: SpillState,
    hash_index_spilled: SpillState,
    memory: Option<uqa_core::memory::MemoryReservation>,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum SpillState {
    #[default]
    InMemory,
    Spilled,
}

impl SpillState {
    fn is_spilled(self) -> bool {
        matches!(self, Self::Spilled)
    }
}

impl From<bool> for SpillState {
    fn from(spilled: bool) -> Self {
        if spilled {
            Self::Spilled
        } else {
            Self::InMemory
        }
    }
}

/// State retained while an in-memory unique-key inner join streams its probe
/// side. At most one output row can be produced per probe row, so the join can
/// preserve batch backpressure without a cardinality-sized output buffer.
struct UniqueHashJoinState {
    build_rows: HybridRowStore,
    hash_index: JoinHashIndex,
    build_left: bool,
}

enum JoinHashIndex {
    /// Simple column keys keep only hashes and row positions. Candidate keys
    /// are verified against the original build row slots.
    Direct(DirectHashIndex),
    /// Evaluated expressions and spill fallback retain canonical byte keys.
    Encoded(HybridHashIndex),
}

impl<'a> HashJoin<'a> {
    #[expect(
        clippy::too_many_arguments,
        reason = "keeps join keys and schema aligned"
    )]
    pub fn new(
        left: Box<dyn PhysicalOperator + 'a>,
        right: Box<dyn PhysicalOperator + 'a>,
        kind: JoinKind,
        left_keys: Vec<ScalarExpr>,
        right_keys: Vec<ScalarExpr>,
        evaluator: SharedExpressionEvaluator<'a>,
        left_nulls: ResultRow,
        right_nulls: ResultRow,
    ) -> Self {
        Self::new_with_work_mem(
            left,
            right,
            kind,
            left_keys,
            right_keys,
            evaluator,
            left_nulls,
            right_nulls,
            DEFAULT_JOIN_WORK_MEM_BYTES,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "keeps join keys and schema aligned"
    )]
    pub fn new_with_work_mem(
        left: Box<dyn PhysicalOperator + 'a>,
        right: Box<dyn PhysicalOperator + 'a>,
        kind: JoinKind,
        left_keys: Vec<ScalarExpr>,
        right_keys: Vec<ScalarExpr>,
        evaluator: SharedExpressionEvaluator<'a>,
        left_nulls: ResultRow,
        right_nulls: ResultRow,
        work_mem_bytes: usize,
    ) -> Self {
        Self::new_with_work_mem_and_predicate(
            left,
            right,
            kind,
            left_keys,
            right_keys,
            None,
            evaluator,
            left_nulls,
            right_nulls,
            work_mem_bytes,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "keeps join keys and schema aligned"
    )]
    pub fn new_with_work_mem_and_predicate(
        left: Box<dyn PhysicalOperator + 'a>,
        right: Box<dyn PhysicalOperator + 'a>,
        kind: JoinKind,
        left_keys: Vec<ScalarExpr>,
        right_keys: Vec<ScalarExpr>,
        predicate: Option<ScalarExpr>,
        evaluator: SharedExpressionEvaluator<'a>,
        left_nulls: ResultRow,
        right_nulls: ResultRow,
        work_mem_bytes: usize,
    ) -> Self {
        let control = ProductionControl::uncontrolled();
        Self::build_with_owned_expressions(
            left,
            right,
            kind,
            control
                .finish(left_keys, None)
                .expect("ordinary left join keys"),
            control
                .finish(right_keys, None)
                .expect("ordinary right join keys"),
            predicate.map(|predicate| {
                control
                    .finish(predicate, None)
                    .expect("ordinary join predicate")
            }),
            evaluator,
            left_nulls,
            right_nulls,
            work_mem_bytes,
            None,
            &control,
        )
        .expect("ordinary hash join construction")
    }

    /// Construct a hash join while preparing supported residual predicates
    /// against its composite output schema. Parameters and constant LIKE
    /// patterns are folded exactly once before any candidate row is probed.
    #[expect(
        clippy::too_many_arguments,
        reason = "keeps join keys and schema aligned"
    )]
    pub fn try_new_with_work_mem_and_predicate(
        left: Box<dyn PhysicalOperator + 'a>,
        right: Box<dyn PhysicalOperator + 'a>,
        kind: JoinKind,
        left_keys: Vec<ScalarExpr>,
        right_keys: Vec<ScalarExpr>,
        predicate: Option<ScalarExpr>,
        evaluator: SharedExpressionEvaluator<'a>,
        left_nulls: ResultRow,
        right_nulls: ResultRow,
        work_mem_bytes: usize,
        params: &[uqa_sql::SQLParam],
    ) -> ExecResult<Self> {
        let control = ProductionControl::uncontrolled();
        Self::build_with_owned_expressions(
            left,
            right,
            kind,
            control
                .finish(left_keys, None)
                .expect("ordinary left join keys"),
            control
                .finish(right_keys, None)
                .expect("ordinary right join keys"),
            predicate.map(|predicate| {
                control
                    .finish(predicate, None)
                    .expect("ordinary join predicate")
            }),
            evaluator,
            left_nulls,
            right_nulls,
            work_mem_bytes,
            Some(params),
            &control,
        )
        .map_err(Into::into)
    }

    pub fn output_has_spilled(&self) -> bool {
        self.output.spilled
    }

    pub fn right_input_has_spilled(&self) -> bool {
        self.right_input_spilled.is_spilled()
    }

    pub fn hash_index_has_spilled(&self) -> bool {
        self.hash_index_spilled.is_spilled()
    }

    /// An explicit choice was priced against filtered inputs. Before a scan
    /// opens, the operator's cardinality may still be the entire table.
    pub(crate) fn with_strategy(mut self, strategy: uqa_sql::plan::JoinExecutionStrategy) -> Self {
        if let Some(left) = strategy.hash_build_left() {
            self.build_left = left;
            self.probe_start = ProbeStart::for_join(self.kind, left, true);
        }
        self
    }

    pub(crate) fn observe_build(
        mut self,
        diagnostics: &'a crate::query::diagnostics::QueryDiagnostics,
        slot: Option<usize>,
    ) -> Self {
        self.build_observation = slot.map(|slot| (diagnostics, slot));
        self
    }

    pub fn builds_left_input(&self) -> bool {
        self.build_left
    }

    fn key_positions(&self, left: bool) -> Option<&[usize]> {
        if left {
            self.left_key_positions.as_deref()
        } else {
            self.right_key_positions.as_deref()
        }
        .map(Vec::as_slice)
    }

    fn positional_keys(&self, left: bool) -> ExecResult<&[usize]> {
        self.key_positions(left)
            .ok_or_else(|| ExecError::Other("direct join key positions are missing".into()))
    }

    fn key_for_side(
        &self,
        left: bool,
        row: &PhysicalRow,
        schema: &RowSchema,
    ) -> ExecResult<Option<EncodedKey>> {
        let (expressions, types) = if left {
            (&self.left_keys, &self.left_key_types)
        } else {
            (&self.right_keys, &self.right_key_types)
        };
        self.key(expressions, types, self.key_positions(left), row, schema)
    }

    fn rebuild_encoded_index(
        &self,
        rows: &mut HybridRowStore,
        build_left: bool,
        budget_bytes: usize,
    ) -> ExecResult<HybridHashIndex> {
        let schema = rows.schema.clone();
        let mut index = HybridHashIndex::new(budget_bytes);
        for row_index in 0..rows.len() {
            let key =
                rows.with_row(row_index, |row| self.key_for_side(build_left, row, &schema))?;
            if let Some(key) = key {
                index.insert(key, row_index)?;
            }
        }
        Ok(index)
    }

    fn build_side(&mut self, build_left: bool, state_budget: usize) -> ExecResult<u64> {
        let row_budget = state_budget / 2;
        let hash_budget = state_budget - row_budget;
        let simple_inner = matches!(self.kind, JoinKind::Inner) && self.predicate.is_none();
        let direct = simple_inner
            && self.key_positions(build_left).is_some()
            && self.key_positions(!build_left).is_some();
        let mut index = if direct {
            JoinHashIndex::Direct(DirectHashIndex::new(hash_budget))
        } else {
            JoinHashIndex::Encoded(HybridHashIndex::new(hash_budget))
        };
        let build = if build_left {
            &mut self.left
        } else {
            &mut self.right
        };
        let mut rows = HybridRowStore::new(build.row_schema().clone(), row_budget);
        let mut null_keys = 0;
        build.open()?;
        while let Some(batch) = if build_left {
            self.left.next()?
        } else {
            self.right.next()?
        } {
            for row in batch.rows {
                match &mut index {
                    JoinHashIndex::Direct(index) => {
                        let positions = self.positional_keys(build_left)?;
                        if let Some(hash) = positional_key_hash(
                            index.hasher(),
                            batch.schema.view(&row),
                            positions,
                            self.key_context(),
                        )? {
                            index.insert(hash, rows.len());
                        } else {
                            null_keys += 1;
                        }
                    }
                    JoinHashIndex::Encoded(index) => {
                        if let Some(key) = self.key_for_side(build_left, &row, &batch.schema)? {
                            index.insert(key, rows.len())?;
                        } else {
                            null_keys += 1;
                        }
                    }
                }
                rows.push(row)?;
            }
        }
        if !build_left {
            self.right_input_spilled = rows.has_spilled().into();
        }
        let probe_kind = self.kind.probe_kind(build_left);
        let retained = if matches!(probe_kind, JoinKind::Full | JoinKind::Right) {
            rows.len()
        } else {
            rows.len() - null_keys
        };
        if retained == 0 && matches!(probe_kind, JoinKind::Inner | JoinKind::Right) {
            return Ok(0);
        }

        if matches!(&index, JoinHashIndex::Direct(direct) if rows.has_spilled() || !direct.is_available())
        {
            drop(index);
            index = JoinHashIndex::Encoded(self.rebuild_encoded_index(
                &mut rows,
                build_left,
                hash_budget,
            )?);
        }
        let unique = match &index {
            JoinHashIndex::Direct(direct) => direct.keys_are_unique(
                &rows,
                &rows.schema,
                self.positional_keys(build_left)?,
                self.key_context(),
            )?,
            JoinHashIndex::Encoded(index) => {
                simple_inner && !rows.has_spilled() && index.is_memory_unique()
            }
        };
        if let JoinHashIndex::Encoded(index) = &index {
            self.hash_index_spilled = index.has_spilled().into();
        }
        if unique {
            self.streaming_unique = Some(UniqueHashJoinState {
                build_rows: rows,
                hash_index: index,
                build_left,
            });
        } else {
            self.streaming = Some(HashJoinState::new(rows, index, build_left, self.kind)?);
        }
        Ok(retained)
    }

    fn key(
        &self,
        expressions: &crate::scalar::PreparedExpressions<Produced<Vec<ScalarExpr>>>,
        types: &[Option<uqa_sql::ColumnType>],
        positions: Option<&[usize]>,
        row: &PhysicalRow,
        schema: &RowSchema,
    ) -> ExecResult<Option<EncodedKey>> {
        if let Some(positions) = positions {
            let view = schema.view(row);
            return encode_typed_non_null_key(
                positions.iter().enumerate().map(|(index, position)| {
                    (
                        view.value_at(*position),
                        types.get(index).and_then(Option::as_ref),
                    )
                }),
                self.key_context(),
            );
        }
        encode_evaluated_join_key(
            expressions.iter().enumerate().map(|(index, expression)| {
                let value = self.evaluator.evaluate_physical_with_function_states(
                    expression,
                    schema,
                    row,
                    expressions.calls(),
                )?;
                Ok((Some(value), types.get(index).and_then(Option::as_ref)))
            }),
            self.key_context(),
        )
    }

    fn matches(&self, row: &PhysicalRow) -> ExecResult<bool> {
        if let Some(predicate) = self.prepared_predicate.as_ref() {
            return Ok(predicate.keep_row(&self.schema.view(row))?);
        }
        self.predicate.as_ref().map_or(Ok(true), |predicate| {
            Ok(truthy(
                &self.evaluator.evaluate_physical_with_function_states(
                    predicate,
                    &self.schema,
                    row,
                    predicate.calls(),
                )?,
            )?)
        })
    }

    fn next_streaming_unique(
        &mut self,
        state: &mut UniqueHashJoinState,
        demand: Option<std::num::NonZeroUsize>,
    ) -> ExecResult<Option<Batch>> {
        loop {
            let probe = if state.build_left {
                self.right.as_mut()
            } else {
                self.left.as_mut()
            };
            let next = self.probe_pending.pull(probe, demand)?;
            let Some(batch) = next else {
                return Ok(None);
            };
            let mut output = Vec::with_capacity(batch.rows.len());
            for probe_row in batch.rows {
                let index = match &state.hash_index {
                    JoinHashIndex::Direct(index) => {
                        let build_positions = self.positional_keys(state.build_left)?;
                        let probe_positions = self.positional_keys(!state.build_left)?;
                        let probe = batch.schema.view(&probe_row);
                        let context = self.key_context();
                        DirectMatches::for_probe(index, probe, probe_positions, context)?.next(
                            index,
                            &state.build_rows,
                            build_positions,
                            probe,
                            probe_positions,
                            context,
                        )?
                    }
                    JoinHashIndex::Encoded(index) => {
                        let Some(key) =
                            self.key_for_side(!state.build_left, &probe_row, &batch.schema)?
                        else {
                            continue;
                        };
                        match index.memory_match_summary(&key) {
                            Some(MemoryMatchSummary::Single(index)) => Some(index),
                            _ => None,
                        }
                    }
                };
                let Some(index) = index else { continue };
                let merged = if state.build_left {
                    state.build_rows.with_row(index, |build_row| {
                        Ok(PhysicalRow::concat_right_owned(build_row, probe_row))
                    })?
                } else {
                    state.build_rows.with_row(index, |build_row| {
                        Ok(PhysicalRow::concat_left_owned(probe_row, build_row))
                    })?
                };
                output.push(merged);
            }
            if !output.is_empty() {
                return Ok(Some(Batch::from_physical_rows(self.schema.clone(), output)));
            }
        }
    }
}

impl HashJoin<'_> {
    fn initialize(&mut self, demanded: bool) -> ExecResult<()> {
        self.output.remaining = None;
        self.left_key_types = self
            .left_keys
            .iter()
            .map(|key| self.evaluator.expression_type(key, self.left.row_schema()))
            .collect::<Result<_, _>>()?;
        self.right_key_types = self
            .right_keys
            .iter()
            .map(|key| self.evaluator.expression_type(key, self.right.row_schema()))
            .collect::<Result<_, _>>()?;
        self.streaming_unique = None;
        self.output.spilled = false;
        self.right_input_spilled = SpillState::InMemory;
        self.hash_index_spilled = SpillState::InMemory;

        let defer = matches!(self.probe_start, ProbeStart::AfterBuild);
        if !defer {
            let probe = if self.build_left {
                self.right.as_mut()
            } else {
                self.left.as_mut()
            };
            probe.open()?;
            let single = demanded || matches!(self.probe_start, ProbeStart::FirstRow);
            if !self.probe_pending.prefetch(probe, single)? {
                return Ok(());
            }
        }
        let observation = self.build_observation;
        let mut build = || self.build_side(self.build_left, self.work_mem_bytes / 2);
        match observation {
            Some((diagnostics, slot)) => diagnostics.measure_hash_build(slot, build)?,
            None => {
                build()?;
            }
        }
        if defer && (self.streaming.is_some() || self.streaming_unique.is_some()) {
            let probe = if self.build_left {
                self.right.as_mut()
            } else {
                self.left.as_mut()
            };
            probe.open()?;
        }
        Ok(())
    }

    fn pull(&mut self, demand: Option<std::num::NonZeroUsize>) -> ExecResult<Option<Batch>> {
        if !self.initialized {
            self.initialized = true;
            self.initialize(demand.is_some())?;
        }
        if let Some(mut state) = self.streaming_unique.take() {
            let result = self.next_streaming_unique(&mut state, demand);
            self.streaming_unique = Some(state);
            return result;
        }
        if let Some(mut state) = self.streaming.take() {
            let rows = demand.map_or(crate::batch::DEFAULT_BATCH_SIZE, |rows| {
                rows.get().min(crate::batch::DEFAULT_BATCH_SIZE)
            });
            let result = self.next_streaming(&mut state, rows, demand.is_some());
            self.streaming = Some(state);
            return result;
        }
        self.output.next_pending()
    }
}

impl PhysicalOperator for HashJoin<'_> {
    fn row_schema(&self) -> &RowSchema {
        &self.schema
    }

    fn estimated_cardinality(&self) -> Option<u64> {
        self.estimated_cardinality
    }

    fn open(&mut self) -> ExecResult<()> {
        self.output.remaining = None;
        self.streaming_unique = None;
        self.streaming = None;
        self.probe_pending.clear();
        self.initialized = false;
        self.output.spilled = false;
        self.right_input_spilled = SpillState::InMemory;
        self.hash_index_spilled = SpillState::InMemory;
        Ok(())
    }

    fn next(&mut self) -> ExecResult<Option<Batch>> {
        self.pull(None)
    }

    fn next_with_demand(&mut self, rows: std::num::NonZeroUsize) -> ExecResult<Option<Batch>> {
        self.pull(Some(rows))
    }

    fn close(&mut self) -> ExecResult<()> {
        self.output.remaining = None;
        self.left_key_types.clear();
        self.right_key_types.clear();
        self.streaming_unique = None;
        self.streaming = None;
        self.probe_pending.clear();
        let left = self.left.close();
        let right = self.right.close();
        crate::physical::with_cleanup(left, right, "close right hash-join input")
    }
}

#[cfg(test)]
mod tests;
