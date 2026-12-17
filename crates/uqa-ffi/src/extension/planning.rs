//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Typed plan observations and proposals. The planner checks candidate
//! predicates, copies payloads and ranks proposals using its own cost model.
#![allow(unsafe_code)]

use super::{
    required, submit, views::Arguments, UQAModelAccess, UQAModelArgument, UQAModelDefinition,
};
use crate::{
    abi::{UQAStatus, UQA_DONE},
    boundary,
    callback::Callbacks,
    error::UQAError,
    udf::{self, SharedData},
};
use std::ffi::c_void;
use uqa_core::memory::{BudgetedVec, MemoryBudget};
use uqa_engine::extensions::models::{
    AccessPath, AccessProposal, ModelOptimizer, ModelPlanning, ModelProperties, ModelWork,
};
use uqa_sql::SQLError;

#[repr(C)]
pub struct UQAModelOrder {
    position: u32,
    descending: u8,
    nulls_first: u8,
}

#[repr(C)]
pub struct UQAModelStatistics {
    section: u32,
    records: i64,
    key_bytes: i64,
    value_bytes: i64,
}

#[repr(C)]
pub struct UQAModelCostUnits {
    sequential_row: f64,
    indexed_row: f64,
    predicate: f64,
    output: f64,
    sort: f64,
}

#[repr(C)]
pub struct UQAModelPlan {
    definition: UQAModelDefinition,
    model: u32,
    operation: u32,
    oid: u32,
    object_id: [u8; 16],
    schema_generation: [u8; 16],
    contract: [u8; 32],
    artifact: [u8; 32],
    storage_generation: [u8; 16],
    index_generation: [u8; 16],
    statistics_generation: [u8; 16],
    arguments: *const UQAModelArgument,
    argument_count: usize,
    order: *const UQAModelOrder,
    order_count: usize,
    statistics: *const UQAModelStatistics,
    statistics_count: usize,
    units: UQAModelCostUnits,
}

#[repr(C)]
#[derive(Default)]
pub struct UQAModelWork {
    startup: u64,
    candidates: u64,
    rows: u64,
    decoded_bytes: u64,
    comparisons: u64,
    memory_bytes: u64,
    spill_bytes: u64,
    rescan_startup: u64,
}

#[repr(C)]
pub struct UQAModelKey {
    positions: *const u32,
    count: usize,
}

type Propose =
    unsafe extern "C" fn(*const UQAModelPlan, *mut UQAModelProposals<'_>, *mut c_void) -> UQAStatus;
type Estimate = unsafe extern "C" fn(
    *const UQAModelPlan,
    *const UQAModelAccess,
    *mut c_void,
    *mut UQAModelWork,
) -> UQAStatus;
type Properties = unsafe extern "C" fn(*const UQAModelPlan, *mut c_void, *mut usize) -> UQAStatus;

#[repr(C)]
pub struct UQAModelOptimizer {
    propose: Option<Propose>,
    estimate: Option<Estimate>,
    properties: Option<Properties>,
    keys: *const UQAModelKey,
    key_count: usize,
}

pub(super) struct Optimizer {
    data: SharedData,
    propose: Propose,
    estimate: Estimate,
    properties: Option<Properties>,
    keys: BudgetedVec<BudgetedVec<u32>>,
}
impl UQAModelOptimizer {
    pub(super) unsafe fn bind(
        &self,
        data: &SharedData,
        memory: &MemoryBudget,
    ) -> boundary::Result<Optimizer> {
        let mut keys = BudgetedVec::new(memory);
        for key in boundary::span(self.keys, self.key_count)? {
            let mut positions = BudgetedVec::new(memory);
            positions.extend_from_slice(boundary::span(key.positions, key.count)?)?;
            keys.push(positions)?;
        }
        if self.properties.is_none() && !keys.is_empty() {
            return Err(UQAError::invalid(
                "model keys require a properties callback",
            ));
        }
        Ok(Optimizer {
            data: data.clone(),
            propose: required(self.propose)?,
            estimate: required(self.estimate)?,
            properties: self.properties,
            keys,
        })
    }
}

pub struct UQAModelProposals<'a> {
    callbacks: &'a Callbacks<'a>,
    emit: &'a mut dyn FnMut(AccessProposal<'_>) -> Result<(), SQLError>,
}

ffi_fn!(uqa_model_proposals_emit(proposals: *mut UQAModelProposals<'_>, access: *const UQAModelAccess) {
    let proposals = boundary::input_mut(proposals)?;
    submit(proposals.callbacks, || {
        let proposal = boundary::input(access)?.native()?;
        Ok((proposals.emit)(proposal)?)
    })
});

fn plan<T>(
    input: &ModelPlanning<'_>,
    run: impl FnOnce(&UQAModelPlan, &Callbacks<'_>) -> Result<T, SQLError>,
) -> Result<T, SQLError> {
    let definition = input.definition;
    let bytes = definition.model.limits.invocation_bytes.get() as usize;
    input.control.with_limit(bytes, |control| {
        control.check()?;
        let memory = control
            .budget()
            .expect("limited producer has a memory budget");
        let arguments = Arguments::new(
            &definition.operation.arguments,
            input.arguments.iter().copied(),
            control,
            memory,
        )
        .map_err(udf::sql_error)?;
        let mut order = BudgetedVec::new(memory);
        for column in input.order {
            order.push(UQAModelOrder {
                position: column.position,
                descending: column.descending.into(),
                nulls_first: column.nulls_first.into(),
            })?;
        }
        let mut statistics = BudgetedVec::new(memory);
        if let Some(stats) = definition.statistics {
            for section in &stats.sections {
                control.check()?;
                statistics.push(UQAModelStatistics {
                    section: section.section.get(),
                    records: section.records,
                    key_bytes: section.key_bytes,
                    value_bytes: section.value_bytes,
                })?;
            }
        }
        let g = definition.generations;
        let target = definition.target;
        let units = input.units;
        let view = UQAModelPlan {
            definition: UQAModelDefinition {
                format: g.format.0.get(),
                configuration: definition.configuration.into(),
            },
            model: g.model.0.get(),
            operation: target.operation.get(),
            oid: target.oid.get(),
            object_id: target.object_id,
            schema_generation: target.schema_generation,
            contract: g.contract,
            artifact: g.artifact,
            storage_generation: g.storage,
            index_generation: g.index,
            statistics_generation: g.statistics.unwrap_or_default(),
            arguments: arguments.slots.as_ptr(),
            argument_count: arguments.slots.len(),
            order: order.as_ptr(),
            order_count: order.len(),
            statistics: if definition.statistics.is_some() {
                statistics.as_ptr()
            } else {
                std::ptr::null()
            },
            statistics_count: statistics.len(),
            units: UQAModelCostUnits {
                sequential_row: units.sequential_row,
                indexed_row: units.indexed_row,
                predicate: units.predicate,
                output: units.output,
                sort: units.sort,
            },
        };
        let output = run(&view, &Callbacks::detached(memory)?)?;
        control.check()?;
        Ok(output)
    })
}

impl ModelOptimizer for Optimizer {
    fn derive_properties<'a>(
        &'a self,
        input: &'a ModelPlanning<'_>,
    ) -> Result<ModelProperties<'a>, SQLError> {
        let Some(properties) = self.properties else {
            return Ok(ModelProperties::default());
        };
        plan(input, |view, callbacks| {
            let mut key = usize::MAX;
            let status =
                callbacks.invoke(|| unsafe { properties(view, self.data.pointer, &raw mut key) });
            udf::accept(callbacks, status, true)?;
            if status == UQA_DONE {
                return Ok(ModelProperties::default());
            }
            let unique_key = self
                .keys
                .get(key)
                .ok_or_else(|| udf::sql_error(UQAError::invalid("undeclared model key index")))?;
            Ok(ModelProperties { unique_key })
        })
    }
    fn propose(
        &self,
        input: &ModelPlanning<'_>,
        emit: &mut dyn FnMut(AccessProposal<'_>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        plan(input, |view, callbacks| {
            let mut sink = UQAModelProposals { callbacks, emit };
            let status = callbacks
                .invoke(|| unsafe { (self.propose)(view, &raw mut sink, self.data.pointer) });
            udf::accept(callbacks, status, false)
        })
    }
    fn estimate(
        &self,
        input: &ModelPlanning<'_>,
        _path: &AccessPath,
        proposal: AccessProposal<'_>,
    ) -> Result<ModelWork, SQLError> {
        plan(input, |view, callbacks| {
            let access = proposal.into();
            let mut work = UQAModelWork::default();
            let status = callbacks.invoke(|| unsafe {
                (self.estimate)(view, &raw const access, self.data.pointer, &raw mut work)
            });
            udf::accept(callbacks, status, false)?;
            Ok(ModelWork {
                startup: work.startup,
                candidates: work.candidates,
                rows: work.rows,
                decoded_bytes: work.decoded_bytes,
                comparisons: work.comparisons,
                memory_bytes: work.memory_bytes,
                spill_bytes: work.spill_bytes,
                rescan_startup: work.rescan_startup,
            })
        })
    }
}
