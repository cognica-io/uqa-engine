//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Direct, authenticated HTTP access to local and Cloud UQA data planes.
//!
//! [`HttpEngine`] mirrors the embedded engine's asynchronous SQL-shaped surface. It can use an
//! explicit URL and token, environment variables, or the installed `uqa` CLI to resolve a local
//! or Cloud project once during construction.

mod cli_connection;
mod http_engine;
mod http_engine_error;
mod http_limit;
mod http_limit_kind;
pub mod notifications;
mod server_error_envelope;
mod sql_batch_execution;
mod sql_diagnostic;
mod sql_diagnostic_category;
mod sql_execution;
mod sql_parameter;
mod sql_statement;
mod sql_stream;
mod sql_stream_frame;

pub use http_engine::HttpEngine;
pub use http_engine_error::HttpEngineError;
pub use http_limit::HttpLimit;
pub use http_limit_kind::HttpLimitKind;
pub use secrecy::SecretString;
pub use sql_batch_execution::SQLBatchExecution;
pub use sql_diagnostic::SQLDiagnostic;
pub use sql_diagnostic_category::SQLDiagnosticCategory;
pub use sql_execution::SQLExecution;
pub use sql_statement::SQLStatement;
pub use sql_stream::SQLStream;
pub use sql_stream_frame::SQLStreamFrame;
pub use uqa_sql::{AsyncSQLEngine, SQLParam, SQLResult};

pub(crate) fn ensure_tls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
