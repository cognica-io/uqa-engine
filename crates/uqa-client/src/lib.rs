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
pub use uqa_sql_types::{
    AsyncSQLEngine, ColumnType, RowSchema, SQLParam, SQLResult, SQLResultKind,
};

pub(crate) fn apply_tls_config(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| std::sync::Arc::new(rustls::crypto::ring::default_provider()));
    let tls = rustls_platform_verifier::Verifier::new(provider.clone()).and_then(|verifier| {
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(std::sync::Arc::new(verifier))
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(config)
    });
    match tls {
        Ok(config) => builder.tls_backend_preconfigured(config),
        Err(_) => builder.tls_backend_preconfigured(()),
    }
}
