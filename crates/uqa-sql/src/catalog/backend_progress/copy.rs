//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The COPY progress parameters and the corresponding columns of `pg_stat_progress_copy`.

use crate::{copy::CopyDirection, ColumnType};

#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Parameter {
    BytesProcessed,
    BytesTotal,
    TuplesProcessed,
    TuplesExcluded,
    Command,
    Type,
    TuplesSkipped,
}

impl Parameter {
    pub fn output_name(self) -> &'static str {
        super::NAMES[super::NAMES.len() - super::PARAMETER_COUNT + self as usize]
    }

    pub const fn labels(self) -> &'static [(i64, &'static str)] {
        const COMMANDS: &[(i64, &str)] = &[
            (CopyDirection::From.progress_code(), "COPY FROM"),
            (CopyDirection::To.progress_code(), "COPY TO"),
        ];
        match self {
            Self::Command => COMMANDS,
            Self::Type => &[(1, "FILE"), (2, "PROGRAM"), (PIPE, "PIPE"), (4, "CALLBACK")],
            _ => &[],
        }
    }
}

/// The frontend pipe used for SQL STDIN and STDOUT.
pub const PIPE: i64 = 3;

impl CopyDirection {
    pub const fn progress_code(self) -> i64 {
        match self {
            Self::From => 1,
            Self::To => 2,
        }
    }
}

#[derive(Clone, Copy)]
pub enum Column {
    PID,
    DatabaseOID,
    DatabaseName,
    RelationOID,
    Parameter(Parameter),
}

pub const COLUMNS: &[(Column, &str, ColumnType)] = &[
    (Column::PID, "pid", ColumnType::Integer),
    (Column::DatabaseOID, "datid", ColumnType::Oid),
    (Column::DatabaseName, "datname", ColumnType::Name),
    (Column::RelationOID, "relid", ColumnType::Oid),
    (
        Column::Parameter(Parameter::Command),
        "command",
        ColumnType::Text,
    ),
    (Column::Parameter(Parameter::Type), "type", ColumnType::Text),
    (
        Column::Parameter(Parameter::BytesProcessed),
        "bytes_processed",
        ColumnType::BigInteger,
    ),
    (
        Column::Parameter(Parameter::BytesTotal),
        "bytes_total",
        ColumnType::BigInteger,
    ),
    (
        Column::Parameter(Parameter::TuplesProcessed),
        "tuples_processed",
        ColumnType::BigInteger,
    ),
    (
        Column::Parameter(Parameter::TuplesExcluded),
        "tuples_excluded",
        ColumnType::BigInteger,
    ),
    (
        Column::Parameter(Parameter::TuplesSkipped),
        "tuples_skipped",
        ColumnType::BigInteger,
    ),
];
