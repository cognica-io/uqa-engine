//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Replay complete raw scores under the statement's spill and cancellation controls.

use crate::query::scored_input::{CapturedScoredEntries, ScoredEntryCapture};
use uqa_core::{CancellationToken, ScoredEntry};
use uqa_scoring::{
    query_calibration::{fit_query_bm25, QueryCalibrationError, DEFAULT_EXPECTED_RELEVANT},
    BayesianBM25Params,
};
use uqa_sql::SQLError;

pub fn calibrate_population(
    population: u64,
    count: Option<f64>,
    visit: impl FnMut(&mut dyn FnMut(f64)) -> Result<(), SQLError>,
) -> Result<BayesianBM25Params, SQLError> {
    fit_query_bm25(
        population,
        count.unwrap_or(DEFAULT_EXPECTED_RELEVANT),
        visit,
    )
    .map_err(|error| match error {
        QueryCalibrationError::Read(error) => error,
        QueryCalibrationError::Invalid(error) => SQLError::TypeMismatch(error.to_string()),
    })
}

pub fn calibrate_text_leaf(
    population: u64,
    count: Option<f64>,
    bytes: usize,
    cancellation: CancellationToken,
    produce: impl FnOnce(&mut dyn FnMut(ScoredEntry) -> Result<(), SQLError>) -> Result<(), SQLError>,
) -> Result<BayesianBM25Params, SQLError> {
    let mut capture = ScoredEntryCapture::new(bytes, cancellation)?;
    produce(&mut |row| capture.push(row))?;
    let rows = capture.finish()?;
    calibrate_captured(population, count, &rows)
}

pub(crate) fn calibrate_captured(
    population: u64,
    count: Option<f64>,
    rows: &CapturedScoredEntries,
) -> Result<BayesianBM25Params, SQLError> {
    calibrate_population(population, count, |visit| {
        for row in rows.replay()? {
            visit(row?.score);
        }
        Ok(())
    })
}
