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
    Rescans,
    Alternatives,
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
            Self::Rescans | Self::Alternatives => return Series.propose(input, emit),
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
            Self::Rescans | Self::Alternatives => {
                let (start, repeat, count) = if path.section == layout::SAMPLES {
                    (1, 1000, 3)
                } else if path.section == layout::TIMES {
                    (80, 1, 2)
                } else {
                    (100, 100, 1)
                };
                result = ModelWork {
                    startup: start,
                    rescan_startup: repeat,
                    candidates: 3,
                    rows: if matches!(self, Self::Alternatives) {
                        count
                    } else {
                        2
                    },
                    decoded_bytes: 0,
                    comparisons: 0,
                    memory_bytes: 0,
                    spill_bytes: 0,
                };
            }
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

#[test]
fn lateral_selection_accounts_for_the_number_of_rescans() {
    let (db, trace) = instrumented(Hook::Rescans);
    for (count, section) in [(1, layout::SAMPLES), (4, layout::TIMES)] {
        let values = vec!["(100::bigint)"; count].join(",");
        let sql=format!("SELECT r.timestamp_ns FROM (VALUES {values}) b(lo) CROSS JOIN LATERAL uqa_data_model.scan('readings','window',b.lo,200,0::float8,99::float8) r");
        let plan = access(&db, &sql);
        assert_eq!(plan["Access ID"], section.0.get(), "{count} {plan}");
        assert_eq!(rows(&db, &sql).len(), count);
        assert_eq!(trace.trace().selected.last(), Some(&section));
    }
}

#[rstest::rstest]
fn a_model_proposal_limit_does_not_reject_a_larger_join_search(#[values(4, 7)] sources: usize) {
    use std::fmt::Write;
    let (db, _) = instrumented(Hook::Alternatives);
    let scan = FULL.strip_prefix("SELECT * FROM ").unwrap();
    let mut sql = format!("SELECT s0.series_id FROM {scan} s0");
    for i in 1..sources {
        write!(
            sql,
            " JOIN {scan} s{i} ON s{}.series_id=s{i}.series_id",
            i - 1
        )
        .unwrap();
    }
    let plan = explain(&db, &sql);
    let nodes = plan["Physical Plans"].as_array().unwrap();
    assert_eq!(nodes.len(), sources, "{plan}");
    assert!(nodes.iter().all(|node| node["Access Alternatives"] == 3));
    assert!(!rows(&db, &sql).is_empty());
}
