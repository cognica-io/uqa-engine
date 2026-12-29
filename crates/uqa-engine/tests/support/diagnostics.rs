//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Assertions for structured SQL errors in Engine integration tests.

use uqa_engine::Engine;
use uqa_sql::SQLError;

/// The primary diagnostic and the DETAIL and HINT visible through any attached context.
pub(crate) fn diagnostic(
    engine: &Engine,
    sql: &str,
) -> (String, String, Option<String>, Option<String>) {
    let error = engine.sql(sql, &[]).expect_err(sql);
    let SQLError::Diagnostic {
        sqlstate, message, ..
    } = error.primary()
    else {
        panic!("{sql}: expected diagnostic fields: {error:?}");
    };
    (
        sqlstate.clone(),
        message.clone(),
        error.detail().map(str::to_owned),
        error.hint().map(str::to_owned),
    )
}

/// Read the SQLSTATE, primary message and DETAIL returned to the SQL caller.
pub(crate) fn error_with_detail(engine: &Engine, sql: &str) -> (String, String, Option<String>) {
    let error = engine.sql(sql, &[]).expect_err(sql);
    (
        error.sqlstate().unwrap_or_default().to_owned(),
        error.to_string(),
        error.detail().map(str::to_owned),
    )
}
