//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The catalog declaration shared by progress reporting, view execution and `pg_get_viewdef`.

use super::ProgressCommand;
use crate::ColumnType;
use uqa_core::Value;

#[derive(Clone, Copy)]
pub struct View {
    pub command: ProgressCommand,
    pub columns: &'static [Column],
}

#[derive(Clone, Copy)]
pub enum Column {
    PID,
    DatabaseOID,
    DatabaseName,
    RelationOID,
    /// The command phase and the current access method's optional build subphase.
    IndexBuildPhase,
    Parameter {
        name: &'static str,
        index: usize,
        output: Output,
    },
}

impl Column {
    pub const fn name(self) -> &'static str {
        match self {
            Self::PID => "pid",
            Self::DatabaseOID => "datid",
            Self::DatabaseName => "datname",
            Self::RelationOID => "relid",
            Self::IndexBuildPhase => "phase",
            Self::Parameter { name, .. } => name,
        }
    }

    pub const fn ty(self) -> ColumnType {
        match self {
            Self::PID => ColumnType::Integer,
            Self::DatabaseOID | Self::RelationOID => ColumnType::Oid,
            Self::DatabaseName => ColumnType::Name,
            Self::IndexBuildPhase => ColumnType::Text,
            Self::Parameter { output, .. } => match output {
                Output::Counter | Output::NullableCounter(_) => ColumnType::BigInteger,
                Output::OID => ColumnType::Oid,
                Output::Labels(_) => ColumnType::Text,
                Output::Milliseconds => ColumnType::DoublePrecision,
            },
        }
    }
}

#[derive(Clone, Copy)]
pub enum Output {
    Counter,
    NullableCounter(i32),
    OID,
    Labels(&'static [(i64, &'static str)]),
    Milliseconds,
}

pub const NANOSECONDS_PER_MILLISECOND: u32 = std::time::Duration::from_millis(1).subsec_nanos();

impl Output {
    pub fn value(self, raw: i64) -> Value {
        match self {
            Self::NullableCounter(missing) if raw == i64::from(missing) => Value::Null,
            Self::Counter | Self::NullableCounter(_) | Self::OID => Value::Int(raw),
            Self::Labels(labels) => labels
                .iter()
                .find(|(code, _)| *code == raw)
                .map_or(Value::Null, |(_, label)| Value::Str((*label).into())),
            Self::Milliseconds => Value::Float(raw as f64 / f64::from(NANOSECONDS_PER_MILLISECOND)),
        }
    }
}

pub fn parameter_name(index: usize) -> &'static str {
    super::NAMES[super::NAMES.len() - super::PARAMETER_COUNT + index]
}
