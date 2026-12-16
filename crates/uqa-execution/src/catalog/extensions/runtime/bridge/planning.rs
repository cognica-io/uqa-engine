//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Only the pure optimizer entry points accept these requests. Work is a
//! vector of counts. Planner validates predicates and prices the proposal.
use super::{
    transport::{self, Error},
    values::{Arguments, Slots, Text},
    Model,
};
use serde::{ser::SerializeSeq, Deserialize, Serialize, Serializer};
use serde_json::value::RawValue;
use std::num::NonZeroU32;
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    catalog::extensions::{
        models::{
            AccessPath, AccessPathID, AccessProposal, CandidatePredicate, ModelCostUnits,
            ModelExportKey, ModelGenerations, ModelOptimizer, ModelPlanning, ModelProperties,
            ModelWork, OrderedColumn,
        },
        BoundModelScan, SectionStatistics,
    },
    SQLError,
};

/// A property callback chooses among immutable keys of the deployment.
/// Each choice is checked against the selected operation's output columns.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Optimizer {
    keys: Vec<Vec<u32>>,
}

#[derive(Serialize)]
#[serde(tag = "hook", rename_all = "snake_case")]
enum Hook<'a> {
    Properties,
    Propose,
    Estimate { access: AccessProposal<'a> },
}

#[derive(Serialize)]
struct Request<'a> {
    #[serde(flatten)]
    hook: Hook<'a>,
    export: ModelExportKey,
    target: BoundModelScan,
    configuration: &'a str,
    generations: ModelGenerations,
    statistics: Option<Sections<'a>>,
    arguments: &'a Arguments<'a>,
    order: &'a [OrderedColumn],
    units: ModelCostUnits,
}

struct Sections<'a>(&'a [SectionStatistics]);
impl Serialize for Sections<'_> {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Counts {
            section: NonZeroU32,
            records: Text<i64>,
            key_bytes: Text<i64>,
            value_bytes: Text<i64>,
        }
        let mut seq = output.serialize_seq(Some(self.0.len()))?;
        for section in self.0 {
            seq.serialize_element(&Counts {
                section: section.section,
                records: Text(section.records),
                key_bytes: Text(section.key_bytes),
                value_bytes: Text(section.value_bytes),
            })?;
        }
        seq.end()
    }
}

impl Model {
    fn plan<T>(
        &self,
        input: &ModelPlanning<'_>,
        hook: Hook<'_>,
        read: impl FnOnce(&RawValue, ProductionControl<'_>) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let definition = input.definition;
        let bytes = usize::try_from(definition.model.limits.invocation_bytes.get())
            .map_err(|_| Error::Protocol)?;
        input.control.with_limit(bytes, |control| {
            let arguments = Arguments::new(
                &definition.operation.arguments,
                Slots::Planning(input.arguments),
                control,
            );
            let request = arguments.encode(
                &Request {
                    hook,
                    export: self.hooks.id,
                    target: definition.target,
                    configuration: definition.configuration,
                    generations: definition.generations,
                    statistics: definition.statistics.map(|stats| Sections(&stats.sections)),
                    arguments: &arguments,
                    order: input.order,
                    units: input.units,
                },
                control,
            )?;
            let reply = transport::invoke(self.host.as_ref(), request, control)?;
            read(transport::result(&reply, control)?, control)
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal<'a> {
    path: AccessPathID,
    predicate: Option<CandidatePredicate>,
    revision: NonZeroU32,
    #[serde(borrow)]
    payload: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Counts<'a> {
    startup: &'a str,
    candidates: &'a str,
    rows: &'a str,
    decoded_bytes: &'a str,
    comparisons: &'a str,
    memory_bytes: &'a str,
    spill_bytes: &'a str,
    rescan_startup: &'a str,
}
impl Counts<'_> {
    fn work(&self) -> transport::Result<ModelWork> {
        let count = |text: &str| text.parse().map_err(|_| Error::Protocol);
        Ok(ModelWork {
            startup: count(self.startup)?,
            candidates: count(self.candidates)?,
            rows: count(self.rows)?,
            decoded_bytes: count(self.decoded_bytes)?,
            comparisons: count(self.comparisons)?,
            memory_bytes: count(self.memory_bytes)?,
            spill_bytes: count(self.spill_bytes)?,
            rescan_startup: count(self.rescan_startup)?,
        })
    }
}

impl ModelOptimizer for Model {
    fn derive_properties<'a>(
        &'a self,
        input: &'a ModelPlanning<'_>,
    ) -> Result<ModelProperties<'a>, SQLError> {
        let properties = self.hooks.optimizer.as_ref().ok_or(Error::Protocol)?;
        self.plan(input, Hook::Properties, |result, _| {
            let Some(key) = transport::parse::<Option<usize>>(result)? else {
                return Ok(ModelProperties::default());
            };
            Ok(ModelProperties {
                unique_key: properties.keys.get(key).ok_or(Error::Protocol)?,
            })
        })
    }
    fn propose(
        &self,
        input: &ModelPlanning<'_>,
        emit: &mut dyn FnMut(AccessProposal<'_>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.plan(input, Hook::Propose, |result, control| {
            transport::sequence::<SQLError>(result, |token| {
                control.check()?;
                let proposal: Proposal<'_> = transport::parse(token)?;
                let payload = transport::bytes(proposal.payload, control)?;
                emit(AccessProposal {
                    path: proposal.path,
                    predicate: proposal.predicate,
                    revision: proposal.revision,
                    payload: &payload,
                })
            })
        })
    }
    fn estimate(
        &self,
        input: &ModelPlanning<'_>,
        _path: &AccessPath,
        proposal: AccessProposal<'_>,
    ) -> Result<ModelWork, SQLError> {
        self.plan(input, Hook::Estimate { access: proposal }, |result, _| {
            Ok(transport::parse::<Counts<'_>>(result)?.work()?)
        })
    }
}
