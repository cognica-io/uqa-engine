//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Optional distribution hints describe spans, never admissible values.
//! All paths apply the original time and value residuals and validate before
//! the first read. ANALYZE supersedes the estimated population.
use super::{
    codec,
    layout::{SAMPLES, TIMES, TOTAL, VALUES, WINDOW},
    ModelError, ModelResult, Series, Value,
};
use std::num::NonZeroU64;
use uqa_engine::extensions::models::{
    AccessPath, AccessPathID, AccessProposal, CandidateCondition, CandidatePredicate,
    ModelArgument, ModelOptimizer, ModelPlanning, ModelWork, SectionID,
};
use uqa_sql::SQLError;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Configuration {
    expected_records: Option<NonZeroU64>,
    time_span_ns: Option<NonZeroU64>,
    value_span: Option<f64>,
}

impl Configuration {
    pub(super) fn read(text: &str) -> ModelResult<Self> {
        let crate::model_support::Object(config) =
            serde_json::from_str::<crate::model_support::Object<Self>>(text)
                .map_err(|_| ModelError::Invalid("invalid sample distribution"))?;
        if config.value_span.is_some_and(|v| !v.is_finite() || v <= 0.) {
            return Err(ModelError::Invalid("expected positive finite value span"));
        }
        Ok(config)
    }
}

// The cross-series window declares (start, end, lower, upper) and
// returns (series, timestamp, sequence, value [, quality]).
const TIME_WINDOW: CandidatePredicate = CandidatePredicate {
    rule: TIMES.0,
    column: 1,
    condition: CandidateCondition::HalfOpen { start: 0, end: 1 },
};
const VALUE_WINDOW: CandidatePredicate = CandidatePredicate {
    rule: VALUES.0,
    column: 3,
    condition: CandidateCondition::HalfOpen { start: 2, end: 3 },
};

pub(super) fn predicate(
    operation: uqa_engine::extensions::models::OperationID,
    section: SectionID,
) -> Option<CandidatePredicate> {
    if operation != WINDOW {
        return None;
    }
    match section {
        TIMES => Some(TIME_WINDOW),
        VALUES => Some(VALUE_WINDOW),
        _ => None,
    }
}

fn fraction(
    input: &ModelPlanning<'_>,
    config: &Configuration,
    bounds: CandidatePredicate,
) -> Option<f64> {
    let get = |index: u32| match input.arguments.get(index as usize)? {
        ModelArgument::Known(value) => Some(*value),
        _ => None,
    };
    let CandidateCondition::HalfOpen { start, end } = bounds.condition else {
        return None;
    };
    let start = get(start)?;
    let end = get(end)?;
    let width = match (bounds, start, end) {
        (TIME_WINDOW, Value::Int(a), Value::Int(b)) if a <= b => {
            a.abs_diff(*b) as f64 / config.time_span_ns?.get() as f64
        }
        (VALUE_WINDOW, Value::Float(a), Value::Float(b)) if a <= b => (b - a) / config.value_span?,
        _ => return None,
    };
    Some(width.min(1.))
}

impl ModelOptimizer for Series {
    fn derive_properties<'a>(
        &'a self,
        input: &'a ModelPlanning<'_>,
    ) -> Result<uqa_engine::extensions::models::ModelProperties<'a>, SQLError> {
        Ok(uqa_engine::extensions::models::ModelProperties {
            unique_key: if input.definition.operation.id == super::layout::COUNT {
                &[]
            } else {
                super::layout::ENTITY_KEY
            },
        })
    }

    fn propose(
        &self,
        input: &ModelPlanning<'_>,
        emit: &mut dyn FnMut(AccessProposal<'_>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let operation = input.definition.operation.id;
        let mut add = |section: SectionID| {
            emit(AccessProposal {
                predicate: predicate(operation, section),
                ..AccessProposal::complete(AccessPathID(section.0))
            })
        };
        if operation == WINDOW {
            add(TIMES)?;
            add(VALUES)?;
        }
        Ok(())
    }

    fn estimate(
        &self,
        input: &ModelPlanning<'_>,
        path: &AccessPath,
        proposal: AccessProposal<'_>,
    ) -> Result<ModelWork, SQLError> {
        input.control.check()?;
        let definition = input.definition;
        let config = Configuration::read(definition.configuration)?;
        let records = definition
            .statistics
            .and_then(|stats| stats.sections.iter().find(|s| s.section == SAMPLES.0))
            .and_then(|section| u64::try_from(section.records).ok())
            .or_else(|| config.expected_records.map(NonZeroU64::get))
            .unwrap_or_else(|| u64::from(definition.model.limits.batch_rows.get()));
        let count = path.section == TOTAL;
        let candidates = if count {
            1
        } else {
            let selectivity = proposal
                .predicate
                .and_then(|bounds| fraction(input, &config, bounds))
                .unwrap_or(1.);
            (records as f64 * selectivity).ceil() as u64
        };
        let rows = if definition.operation.id == WINDOW {
            let by_time = fraction(input, &config, TIME_WINDOW).unwrap_or(1.);
            let by_value = fraction(input, &config, VALUE_WINDOW).unwrap_or(1.);
            ((records as f64 * by_time * by_value).ceil() as u64).min(candidates)
        } else {
            candidates
        };
        let height = u64::from(records.max(1).ilog2()) + 1;
        let index = path.section == TIMES || path.section == VALUES;
        let data_bytes = if count {
            size_of::<i64>()
        } else {
            codec::KEY_BYTES + codec::payload_width(definition.generations.format)
        };
        let width = data_bytes
            + match path.section {
                TIMES => codec::KEY_BYTES,
                VALUES => codec::value_key_width(definition.generations.format),
                _ => 0,
            };
        let startup = if index { height } else { 1 };
        let residuals = input.arguments.len() as u64;
        Ok(ModelWork {
            startup,
            rescan_startup: startup,
            rows,
            candidates,
            decoded_bytes: candidates.saturating_mul(width as u64),
            comparisons: candidates.saturating_mul(residuals + if index { height } else { 0 }),
            memory_bytes: size_of::<super::reads::Scan>() as u64,
            spill_bytes: 0,
        })
    }
}
