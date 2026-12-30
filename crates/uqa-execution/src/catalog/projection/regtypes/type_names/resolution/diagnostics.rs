//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Selected type diagnostics stream borrowed names into one admitted destination.

use uqa_core::memory::ProductionControl;
use uqa_sql::SQLError;

#[cfg(test)]
mod tests;

#[cfg(test)]
use super::routine;
use super::QualifiedNames;

pub(super) fn cross_database(names: &[String], control: &ProductionControl<'_>) -> SQLError {
    match control.format(format_args!(
        "cross-database references are not implemented: {}",
        QualifiedNames(names),
    )) {
        Ok(message) => {
            let (message, _memory) = message.into_parts();
            SQLError::Unsupported(message)
        }
        Err(error) => error.into(),
    }
}
