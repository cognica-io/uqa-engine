//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Durable views and logical-session catalog/runtime state.

use super::{
    Arc, BTreeMap, CatalogFacade, CatalogIndexRow, ColumnStatsInput, DocId, DocumentStore, Engine,
    SQLError, StorageBackendError, StorageBackendResult, StoredView, StoredViewKind, TableState,
    Value,
};
#[cfg(test)]
use uqa_planner::QueryPlan;

type AnalyzeValues = BTreeMap<String, analyze_helpers::ColumnAnalyzeValues>;
type AnalyzeNullCounts = BTreeMap<String, u64>;

mod activity;
mod analyze;
mod analyze_helpers;
mod backend_memory;
mod clocks;
mod portals;
pub(crate) use portals::{RetainedCatalogSnapshot, RetainedStatementTables, StatementReadSnapshot};
mod parameter_registry;
mod schemas;
pub(crate) use parameter_registry::{SessionParameterRegistry, StartupSource};
mod parameters;
mod search_path;
mod statement_gate_guard;
mod terminations;
pub(crate) use search_path::{
    default_search_path, effective_search_path, BorrowedSearchPath, LockedSearchPath,
};
pub(crate) use terminations::SessionTerminations;
mod settings;
pub(crate) use settings::restore_runtime_parameter;
mod index_build;
mod vacuum;
mod views;

use analyze_helpers::collect_analyze_values;

#[cfg(test)]
use uqa_sql::binding::view_dependencies::sequence_function_reference_mut;

#[cfg(test)]
mod tests;

mod directional_query;
mod retained_query;
