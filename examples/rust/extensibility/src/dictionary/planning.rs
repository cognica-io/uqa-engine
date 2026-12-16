//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A probe binds one typed argument. A custom plan can pre-encode the
//! physical key. Generic and lateral uses bind the value on each invocation.
use super::{
    ordered, AccessPath, Dictionary, ModelError, ModelOptimizer, ModelResult, Value, ITEMS, PROBE,
    WALK, WORD,
};
use std::num::NonZeroU32;
use uqa_engine::extensions::models::{
    AccessProposal, CandidateCondition, CandidatePredicate, ModelArgument, ModelPlanning,
    ModelProperties, ModelWork,
};
use uqa_sql::SQLError;

const MATCH: CandidatePredicate = CandidatePredicate {
    rule: PROBE.0,
    column: 0,
    condition: CandidateCondition::Equal { argument: 0 },
};
impl ModelOptimizer for Dictionary {
    fn derive_properties<'a>(
        &'a self,
        _: &'a ModelPlanning<'_>,
    ) -> Result<ModelProperties<'a>, SQLError> {
        Ok(ModelProperties {
            unique_key: &[MATCH.column],
        })
    }
    fn propose(
        &self,
        input: &ModelPlanning<'_>,
        emit: &mut dyn FnMut(AccessProposal<'_>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let key = match input.arguments {
            [ModelArgument::Known(Value::Int(item))] => Some(ordered(*item)),
            _ => None,
        };
        emit(AccessProposal {
            predicate: Some(MATCH),
            payload: key.as_ref().map_or(&[][..], <[_; WORD]>::as_slice),
            ..AccessProposal::complete(PROBE)
        })
    }
    fn estimate(
        &self,
        input: &ModelPlanning<'_>,
        path: &AccessPath,
        proposal: AccessProposal<'_>,
    ) -> Result<ModelWork, SQLError> {
        input.control.check()?;
        let population = input
            .definition
            .statistics
            .and_then(|s| s.sections.iter().find(|s| s.section == ITEMS.0))
            .and_then(|s| u64::try_from(s.records).ok())
            .unwrap_or_else(|| u64::from(input.definition.model.limits.batch_rows.get()));
        let seeks = if path.id == PROBE {
            1 + u64::from(population.max(1).ilog2())
        } else {
            1
        };
        let candidates = if path.id == PROBE {
            population.min(1)
        } else {
            population
        };
        Ok(ModelWork {
            startup: seeks + u64::from(proposal.payload.is_empty()),
            rescan_startup: seeks,
            candidates,
            rows: candidates.min(1),
            comparisons: candidates,
            decoded_bytes: candidates.saturating_mul((2 * WORD) as u64),
            memory_bytes: size_of::<super::Cursor>() as u64,
            spill_bytes: 0,
        })
    }
}

pub(super) fn bind(access: AccessProposal<'_>, item: i64) -> ModelResult<([u8; WORD], bool)> {
    if access == AccessProposal::complete(WALK) {
        return Ok((ordered(item), false));
    }
    if access.path != PROBE || access.revision != NonZeroU32::MIN || access.predicate != Some(MATCH)
    {
        return Err(ModelError::Protocol("invalid inventory lookup"));
    }
    let key = if access.payload.is_empty() {
        ordered(item)
    } else {
        let bytes = super::word(access.payload)?;
        if crate::model_support::signed_word(bytes) != item {
            return Err(ModelError::Protocol(
                "inventory key does not match argument",
            ));
        }
        bytes
    };
    Ok((key, true))
}
