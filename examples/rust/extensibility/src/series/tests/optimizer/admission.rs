//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Invalid proposals fail before an invocation has a chance to issue a read.
use super::*;
use std::sync::Arc;
use uqa_engine::extensions::models::{
    AccessPath, AccessPathID, AccessProposal, CandidateCondition, CandidatePredicate,
    ModelOptimizer, ModelPlanning, ModelProperties, ModelWork,
};
#[derive(Clone, Copy, Debug)]
enum Hook {
    Decline,
    Duplicate,
    Malformed,
    WrongType,
    Key,
    ZeroCost,
    Rows,
    Stop,
    Repeated,
    Limit,
    Missing,
}

impl ModelOptimizer for Hook {
    fn derive_properties<'a>(
        &'a self,
        _: &'a ModelPlanning<'_>,
    ) -> Result<ModelProperties<'a>, SQLError> {
        Ok(ModelProperties {
            unique_key: if matches!(self, Self::Key) {
                &[0, 0]
            } else {
                &[]
            },
        })
    }

    fn propose(
        &self,
        input: &ModelPlanning<'_>,
        emit: &mut dyn FnMut(AccessProposal<'_>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let complete = AccessProposal::complete(AccessPathID(layout::SAMPLES.0));
        let mut choice = AccessProposal::complete(AccessPathID(layout::TIMES.0));
        let mut predicate = CandidatePredicate {
            rule: layout::TIMES.0,
            column: 1,
            condition: CandidateCondition::HalfOpen { start: 0, end: 1 },
        };
        match self {
            Self::Decline | Self::Key | Self::ZeroCost | Self::Rows => return Ok(()),
            Self::Stop => panic!("intentional planning failure"),
            Self::Limit => {
                for _ in 0..input.definition.model.limits.steps.get() {
                    emit(complete)?;
                }
                return Ok(());
            }
            Self::Duplicate => {
                emit(complete)?;
                Series.propose(input, emit)?;
                return Series.propose(input, emit);
            }
            Self::Malformed => predicate.column = u32::MAX,
            Self::WrongType => predicate.condition = CandidateCondition::Equal { argument: 2 },
            Self::Repeated => {
                predicate.condition = CandidateCondition::HalfOpen { start: 0, end: 0 }
            }
            Self::Missing => choice.path = AccessPathID(layout::TOTAL.0),
        }
        choice.predicate = Some(predicate);
        // Even a bridge that ignores the emitter's diagnostic cannot mask it.
        let _ = emit(choice);
        Ok(())
    }
    fn estimate(
        &self,
        input: &ModelPlanning<'_>,
        path: &AccessPath,
        proposal: AccessProposal<'_>,
    ) -> Result<ModelWork, SQLError> {
        let mut result = Series.estimate(input, path, proposal)?;
        match self {
            Self::ZeroCost => result.startup = 0,
            Self::Rows => result.rows = result.candidates + 1,
            _ => {}
        }
        Ok(result)
    }
}

fn instrumented(hook: Hook) -> (Engine, Instrumented) {
    let trace = Instrumented {
        planner: Some(Arc::new(hook)),
        ..Default::default()
    };
    let mut package = manifest();
    package.extensions[0].models[0].limits.steps = NonZeroU32::new(64).unwrap();
    let startup = configured(
        MODEL,
        package,
        trace.clone(),
        include_bytes!("admission.rs"),
    )
    .unwrap();
    (with_startup(startup), trace)
}

#[test]
fn errors_cannot_be_converted_to_baseline_plans() {
    for hook in [
        Hook::Malformed,
        Hook::Missing,
        Hook::WrongType,
        Hook::Repeated,
        Hook::Key,
        Hook::ZeroCost,
        Hook::Rows,
        Hook::Stop,
        Hook::Limit,
    ] {
        let (db, trace) = instrumented(hook);
        let state = if matches!(hook, Hook::Stop) {
            "XX000"
        } else {
            "22023"
        };
        fails(&db, WINDOW, state);
        assert!(trace.trace().selected.is_empty(), "{hook:?}");
        assert_eq!(rows(&db, "SELECT 1").len(), 1);
    }
}

#[test]
fn identical_proposals_are_coalesced_and_declining_keeps_the_baseline() {
    for (hook, expected, section) in [
        (Hook::Duplicate, 3, layout::VALUES),
        (Hook::Decline, 1, layout::SAMPLES),
    ] {
        let (db, trace) = instrumented(hook);
        assert_eq!(access(&db, WINDOW)["Access Alternatives"], expected);
        assert_eq!(rows(&db, WINDOW).len(), 1);
        assert_eq!(trace.trace().selected, [section]);
    }
}
