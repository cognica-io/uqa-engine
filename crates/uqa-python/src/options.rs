//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compression, database-format, and scoring-mode option parsing.

use super::{PyResult, PyValueError, SQLiteCompressionOptions};

pub(super) fn compression_options(
    codec: &str,
    page_size: Option<u32>,
    chunk_pages: Option<u32>,
    level: Option<i32>,
) -> PyResult<SQLiteCompressionOptions> {
    SQLiteCompressionOptions::from_parts(
        codec.parse().map_err(PyValueError::new_err)?,
        page_size,
        chunk_pages,
        level,
    )
    .map_err(PyValueError::new_err)
}

pub(super) fn scoring_mode(
    scoring: &str,
    count: Option<f64>,
) -> PyResult<uqa_sql::retrieval::TextScoringMode> {
    scoring
        .parse::<uqa_sql::retrieval::TextScoringMode>()
        .and_then(|mode| mode.with_expected_relevant(count))
        .map_err(PyValueError::new_err)
}
