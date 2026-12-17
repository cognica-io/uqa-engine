//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Node.js bindings for the UQA engine.
//!
//! Heavy operations (SQL, searches, calibration) are exposed as
//! Promise-returning methods executed on the libuv thread pool so the
//! JavaScript event loop never blocks; `*Sync` variants exist for
//! scripts and tests. SQL callbacks return to the owning JavaScript
//! thread through Node-API threadsafe functions.

// The Node-API value-conversion traits (`ToNapiValue` / `FromNapiValue`)
// are `unsafe fn`s over raw `napi_env` pointers; implementing them is
// the whole point of this crate, so the workspace-wide `unsafe_code`
// deny is relaxed here.
#![allow(unsafe_code)]
// napi-exported functions must take owned `String` arguments.
#![allow(clippy::needless_pass_by_value)]

use std::collections::BTreeMap;
use std::path::Path;

use napi::bindgen_prelude::*;
use napi_derive::napi;

use uqa_core::Value;
use uqa_engine::migration::{migrate_python_database, PythonMigrationReport};
use uqa_engine::{
    Engine as CoreEngine, HybridSearchParams, RobustHybridSearchParams, SQLParam as CoreSQLParam,
    SQLResult as CoreSQLResult, ScoredEntry,
};
use uqa_scoring::CalibrationReport as CoreCalibrationReport;
use uqa_storage_sqlite::SQLiteCompressionOptions;

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

mod api;
mod backup;
mod callbacks;
mod engine;
mod extensions;
mod http_engine;
mod input;
mod notifications;
mod promise;
mod results;
mod tasks;
mod value;

pub use api::*;
pub use backup::{create_backup_repository, open_backup_repository};
pub use callbacks::{JSFunctionOptions, JSFunctionVolatility};
pub use engine::Engine;
pub use extensions::{ExtensionRegistry, ExtensionValue, PACKAGE_PROTOCOL};
pub use http_engine::{
    HttpEngine, HttpEngineCloudOptions, HttpEngineLocalOptions, HttpSQLBatchExecution,
    HttpSQLExecution, HttpSQLStream, HttpSQLStreamFrame,
};
pub use results::{
    CalibrationReport, CompressionOptions, MigrationReport, ReliabilityBin, SQLNotice, SQLParam,
    SQLResult, SearchHit,
};
pub use tasks::{
    CalibrationReportTask, EstimateScoringParamsTask, HybridSearchTask, KNNSearchTask,
    LearnScoringParamsTask, RobustHybridSearchTask, RunCypherTask, SQLBatchTask, SQLTask,
    SearchTask, VectorSimilarityTask,
};
pub use value::JSValue;

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
