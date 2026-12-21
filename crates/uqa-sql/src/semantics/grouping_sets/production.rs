//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Distinct sets retain admitted exact identities; hashes select candidates and never establish equality.

use super::{normalization::Normalizer, AnalyzedGroupingSets};
use crate::catalog::work::{compare_bytes, inline, retire_entries, ReferenceWork, Work};
use crate::{
    plan::QueryBlockPlan, routines::RoutineResolution, FunctionTypeResolver, RowSchema, SQLError,
    SQLParam, ScalarExpr,
};
use std::hash::{BuildHasher, Hasher};
use uqa_core::memory::{MemoryReservation, OwnedMap, Produced, ProductionControl, ProductionVec};
use uqa_core::ordering::{sort_by_with_progress, SortProgress};

/// Resolved columns compare by physical slot. Other normalized expressions retain their exact serialized identity.
#[derive(Debug, PartialEq)]
pub(crate) enum GroupingKey<Bytes> {
    Position(usize),
    Expression(Bytes),
}

impl GroupingKey<Produced<Vec<u8>>> {
    pub(super) fn new(
        engine: &dyn FunctionTypeResolver,
        expression: &ScalarExpr,
        schema: &RowSchema,
        params: &[SQLParam],
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::with_normalized(
            engine,
            expression,
            schema,
            params,
            control,
            |key| match key {
                GroupingKey::Position(slot) => Ok(Self::Position(slot)),
                GroupingKey::Expression(expr) => {
                    super::serialization::identity(expr, control).map(Self::Expression)
                }
            },
        )
    }

    /// Normalize each probe to preserve type resolution and SQL errors. Only a stored expression key needs its probe's serialized bytes.
    pub(super) fn first_match<'a, T>(
        engine: &dyn FunctionTypeResolver,
        expression: &ScalarExpr,
        schema: &RowSchema,
        params: &[SQLParam],
        control: &ProductionControl<'_>,
        candidates: impl Iterator<Item = (T, &'a Self)>,
    ) -> Result<Option<T>, SQLError> {
        Self::with_normalized(engine, expression, schema, params, control, |probe| {
            let mut encoded = None;
            for (value, key) in candidates {
                control.check()?;
                let matches = match (key, &probe) {
                    (Self::Position(left), GroupingKey::Position(right)) => left == right,
                    (Self::Expression(left), GroupingKey::Expression(expr)) => {
                        let right = match &encoded {
                            Some(bytes) => bytes,
                            None => encoded.insert(super::serialization::identity(expr, control)?),
                        };
                        left.len() == right.len()
                            && inline(compare_bytes(&mut (), left, right, control))?.is_eq()
                    }
                    _ => false,
                };
                if matches {
                    return Ok(Some(value));
                }
            }
            Ok(None)
        })
    }

    fn with_normalized<T>(
        engine: &dyn FunctionTypeResolver,
        expression: &ScalarExpr,
        schema: &RowSchema,
        params: &[SQLParam],
        control: &ProductionControl<'_>,
        visit: impl FnOnce(GroupingKey<&ScalarExpr>) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        control.check()?;
        if let Some(slot) = super::normalization::column_slot(schema, expression) {
            return visit(GroupingKey::Position(slot));
        }
        let expression = crate::type_resolution::bind_type_introspection_owned(
            expression.copy_for_rewrite(control)?,
            schema,
            params,
            Some(engine),
            control,
        )?;
        let expression = Normalizer {
            engine,
            schema,
            params,
            control: *control,
        }
        .normalize(expression)?;
        match &*expression {
            ScalarExpr::Position(slot) => visit(GroupingKey::Position(*slot)),
            _ => visit(GroupingKey::Expression(&expression)),
        }
    }
}

pub(super) fn expression_identity_with_control(
    engine: &dyn FunctionTypeResolver,
    expression: &ScalarExpr,
    schema: &RowSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<u8>>, SQLError> {
    match GroupingKey::new(engine, expression, schema, params, control)? {
        GroupingKey::Position(slot) => {
            super::serialization::identity(&ScalarExpr::Position(slot), control)
        }
        GroupingKey::Expression(bytes) => Ok(bytes),
    }
}

pub(crate) fn analyze_distinct_grouping_with_control(
    engine: &dyn RoutineResolution,
    block: &QueryBlockPlan,
    schema: &RowSchema,
    outer: Option<&RowSchema>,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Produced<AnalyzedGroupingSets>, SQLError> {
    inline(analyze_distinct_grouping_from(
        engine,
        block,
        schema,
        outer,
        params,
        &mut ReferenceWork {
            control,
            work: &mut (),
        },
    ))
}

pub(crate) async fn analyze_distinct_grouping_from<W: Work + Send>(
    engine: &dyn RoutineResolution,
    block: &QueryBlockPlan,
    schema: &RowSchema,
    outer: Option<&RowSchema>,
    params: &[SQLParam],
    input: &mut ReferenceWork<'_, '_, W>,
) -> Result<Produced<AnalyzedGroupingSets>, SQLError> {
    let control = input.control;
    control.check()?;
    let hashing = std::collections::hash_map::RandomState::new();
    let mut seen = OwnedMap::<(u64, usize), Identity>::new();
    let mut retained = ProductionVec::new(*control);
    retained.reserve(block.grouping_sets.len())?;
    for (index, set) in block.grouping_sets.iter().enumerate() {
        input.checkpoint().await?;
        let mut keys = ProductionVec::new(*control);
        keys.reserve(set.len())?;
        for (position, expression) in set.iter().enumerate() {
            input.checkpoint().await?;
            let expression = super::resolve_grouping_expression_reference_with_control(
                engine,
                expression,
                &block.projections,
                schema,
                outer,
                params,
                control,
            )?;
            let target = block
                .grouping_targets
                .get(index)
                .and_then(|targets| targets[position]);
            let key = match target {
                Some(target) => SetKey::Target(target),
                None => SetKey::Expression(expression_identity_with_control(
                    engine, expression, schema, params, control,
                )?),
            };
            keys.push_produced(control.finish(key, control.empty_reservation())?)?;
        }
        let (keys, memory) = keys.finish()?.into_parts();
        let mut identity = Identity {
            keys,
            _memory: memory,
        };
        identity.canonicalize(input).await?;
        let mut hash = hashing.build_hasher();
        for key in &identity.keys {
            match key {
                SetKey::Target(target) => hash.write_usize(*target),
                SetKey::Expression(bytes) => {
                    hash.write_usize(bytes.len());
                    for chunk in bytes.chunks(4096) {
                        input.checkpoint().await?;
                        hash.write(chunk);
                    }
                }
            }
        }
        let hash = hash.finish();
        let mut collision = 0;
        let mut duplicate = false;
        while let Some(previous) = seen.get(&(hash, collision)) {
            if previous.matches(&identity, input).await? {
                duplicate = true;
                break;
            }
            collision += 1;
        }
        if duplicate {
            retire_entries(identity.keys.into_iter(), control, input.work).await?;
        } else {
            match control.budget() {
                Some(budget) => {
                    seen.insert_budgeted((hash, collision), identity, budget)?;
                }
                None => {
                    seen.insert((hash, collision), identity);
                }
            }
            retained.push_copy(index)?;
        }
    }
    for (_, identity) in seen {
        input.checkpoint().await?;
        retire_entries(identity.keys.into_iter(), control, input.work).await?;
    }
    let (retained, memory) = retained.finish()?.into_parts();
    Ok(control.finish(
        AnalyzedGroupingSets {
            original_count: block.grouping_sets.len(),
            retained,
        },
        memory,
    )?)
}

enum SetKey {
    Target(usize),
    Expression(Produced<Vec<u8>>),
}

struct Identity {
    keys: Vec<SetKey>,
    _memory: Option<MemoryReservation>,
}
impl Identity {
    async fn canonicalize<W: Work + Send>(
        &mut self,
        input: &mut ReferenceWork<'_, '_, W>,
    ) -> Result<(), SQLError> {
        sort_by_with_progress(&mut self.keys, input).await?;
        let mut count = usize::from(!self.keys.is_empty());
        for read in 1..self.keys.len() {
            if !input
                .compare(&self.keys[count - 1], &self.keys[read])
                .await?
                .is_eq()
            {
                self.keys.swap(count, read);
                count += 1;
            }
        }
        retire_entries(self.keys.drain(count..), input.control, input.work).await?;
        Ok(())
    }
    async fn matches<W: Work + Send>(
        &self,
        other: &Self,
        input: &mut ReferenceWork<'_, '_, W>,
    ) -> Result<bool, SQLError> {
        if self.keys.len() != other.keys.len() {
            return Ok(false);
        }
        for (left, right) in self.keys.iter().zip(&other.keys) {
            if !input.compare(left, right).await?.is_eq() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl<W: Work + Send> SortProgress<SetKey, SQLError> for ReferenceWork<'_, '_, W> {
    async fn checkpoint(&mut self) -> Result<(), SQLError> {
        Self::checkpoint(self).await
    }
    async fn compare(
        &mut self,
        left: &SetKey,
        right: &SetKey,
    ) -> Result<std::cmp::Ordering, SQLError> {
        match (left, right) {
            (SetKey::Target(a), SetKey::Target(b)) => Ok(a.cmp(b)),
            (SetKey::Expression(a), SetKey::Expression(b)) => {
                compare_bytes(self.work, a, b, self.control).await
            }
            (SetKey::Target(_), _) => Ok(std::cmp::Ordering::Less),
            (_, SetKey::Target(_)) => Ok(std::cmp::Ordering::Greater),
        }
    }
}
