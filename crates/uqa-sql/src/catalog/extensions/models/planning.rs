//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The immutable part of a model planning request. A package can inspect
//! declarations, previously published statistics and typed argument slots.
//! The planner owns proposal admission, the search and all cost arithmetic.

use super::super::{BoundModelScan, StoredModelStatistics};
use super::{
    AccessPath, AccessPathID, ModelExport, ModelExportKey, ModelFormatID, ModelOperation,
    OrderedColumn,
};
use crate::SQLError;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uqa_core::{
    memory::{AllocationObserver, ObserveAllocations, ProductionControl},
    Value, ValueRetentionError,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ModelGenerations {
    pub contract: [u8; 32],
    pub artifact: [u8; 32],
    pub model: ModelExportKey,
    pub format: ModelFormatID,
    pub storage: [u8; 16],
    pub index: [u8; 16],
    pub statistics: Option<[u8; 16]>,
}

#[derive(Clone, Copy)]
pub struct PlanningDefinition<'a> {
    pub target: BoundModelScan,
    pub package: &'a str,
    pub model: &'a ModelExport,
    pub operation: &'a ModelOperation,
    pub configuration: &'a str,
    pub generations: ModelGenerations,
    pub statistics: Option<&'a StoredModelStatistics>,
}

#[derive(Clone, Copy, Debug)]
pub enum ModelArgument<'a> {
    Known(&'a Value),
    Parameter,
    Outer,
    Expression,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct ModelCostUnits {
    pub sequential_row: f64,
    pub indexed_row: f64,
    pub predicate: f64,
    pub output: f64,
    pub sort: f64,
}

pub struct ModelPlanning<'a> {
    pub definition: PlanningDefinition<'a>,
    /// Positions correspond to the operation's declared argument domains.
    pub arguments: &'a [ModelArgument<'a>],
    pub order: &'a [OrderedColumn],
    pub units: ModelCostUnits,
    pub control: &'a ProductionControl<'a>,
}

/// Typed restrictions on a declared index's leading output slot. Each
/// position refers to an argument evaluated at the original call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum CandidateCondition {
    Equal { argument: u32 },
    HalfOpen { start: u32, end: u32 },
}

/// A rule can reduce the candidate set without dropping a residual.
/// The complete scan predicate is always checked by the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidatePredicate {
    pub rule: NonZeroU32,
    pub column: u32,
    pub condition: CandidateCondition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AccessProposal<'a> {
    pub path: AccessPathID,
    pub predicate: Option<CandidatePredicate>,
    pub revision: NonZeroU32,
    pub payload: &'a [u8],
}

impl AccessProposal<'_> {
    pub const fn complete(path: AccessPathID) -> Self {
        Self {
            path,
            predicate: None,
            revision: NonZeroU32::MIN,
            payload: &[],
        }
    }
}

pub type ModelSourceVisitor<'a> =
    dyn FnMut(PlanningDefinition<'_>, Option<&dyn ModelOptimizer>) -> Result<(), SQLError> + 'a;

/// Counts in physical units. Work and output cardinality are separate so
/// that a residual can reject most rows without hiding the traversal cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ModelWork {
    pub startup: u64,
    pub candidates: u64,
    pub rows: u64,
    pub decoded_bytes: u64,
    pub comparisons: u64,
    pub memory_bytes: u64,
    pub spill_bytes: u64,
    pub rescan_startup: u64,
}

/// An invocation-local key determines the entire output tuple. A key
/// is a contract of the operation across all access paths and snapshots.
/// The zero-based field positions must be distinct and non-nullable.
/// An empty list makes no uniqueness assertion.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModelProperties<'a> {
    pub unique_key: &'a [u32],
}

/// A hook emits borrowed proposals one at a time. An empty stream retains
/// the complete default scan. The host copies only admitted proposals.
pub trait ModelOptimizer: Send + Sync {
    fn derive_properties<'a>(
        &'a self,
        _input: &'a ModelPlanning<'_>,
    ) -> Result<ModelProperties<'a>, SQLError> {
        Ok(ModelProperties::default())
    }

    fn propose(
        &self,
        input: &ModelPlanning<'_>,
        emit: &mut dyn FnMut(AccessProposal<'_>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError>;
    fn estimate(
        &self,
        input: &ModelPlanning<'_>,
        path: &AccessPath,
        proposal: AccessProposal<'_>,
    ) -> Result<ModelWork, SQLError>;
}

/// Equality of physical plans compares exact finite estimates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkCost(u64);

impl WorkCost {
    pub fn new(value: f64) -> Result<Self, SQLError> {
        if !value.is_finite() || value < 0.0 {
            return Err(SQLError::Internal("invalid model access cost".into()));
        }
        Ok(Self(value.to_bits()))
    }
    pub fn get(self) -> f64 {
        f64::from_bits(self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelCosts {
    pub startup: WorkCost,
    pub residual: WorkCost,
    pub total: WorkCost,
    pub rescan: WorkCost,
    pub sort: WorkCost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelOrder {
    pub key: OrderedColumn,
    pub nullable: bool,
    pub family: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SelectedModelAccess {
    pub generations: ModelGenerations,
    pub package: String,
    pub semantic_revision: String,
    pub path: AccessPathID,
    pub predicate: Option<CandidatePredicate>,
    pub revision: NonZeroU32,
    pub payload: Vec<u8>,
    pub work: ModelWork,
    pub costs: ModelCosts,
    pub unknown_arguments: u32,
    pub outer_arguments: u32,
    pub expression_arguments: u32,
    pub order: Vec<ModelOrder>,
    pub ordered_prefix: u32,
    pub maximum_rows: Option<u64>,
    pub unique_key: Vec<u32>,
    pub unique_column: Option<String>,
}

impl ObserveAllocations for SelectedModelAccess {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&self.package)?;
        observer.child(&self.semantic_revision)?;
        observer.child(&self.unique_key)?;
        observer.child(&self.unique_column)?;
        observer.child(&self.order)?;
        observer.child(&self.payload)
    }
}
