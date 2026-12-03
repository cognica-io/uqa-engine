//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Row projections for the wait-event catalog and its set-returning function.

use uqa_core::Value;
use uqa_sql::catalog::wait_events::{definitions, NAMES};

fn values() -> impl Iterator<Item = [Value; 3]> {
    definitions().map(|entry| entry.map(|field| Value::Str(field.into())))
}

pub(super) fn rows() -> Vec<uqa_sql::ResultRow> {
    values()
        .map(|fields| super::helpers::rows::row(NAMES.into_iter().zip(fields)))
        .collect()
}

pub(crate) fn stream() -> crate::PhysicalProjectRows {
    crate::SQLRowStream::new(
        values().map(|fields| Ok(crate::PhysicalRow::from_values(Vec::from(fields)))),
    )
}
