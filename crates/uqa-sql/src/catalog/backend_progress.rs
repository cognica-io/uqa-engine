//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog signature and command names accepted by `pg_stat_get_progress_info`.

use super::{builtin_routines::BuiltinRoutineIdentity, operators::OperandType};
use crate::{ColumnType, SQLError};
use serde::{Deserialize, Serialize};

pub mod analyze;
pub mod base_backup;
pub mod cluster;
pub mod copy;
pub mod create_index;
pub mod vacuum;
pub mod view;

pub const NAMES: &[&str] = &[
    "cmdtype", "pid", "datid", "relid", "param1", "param2", "param3", "param4", "param5", "param6",
    "param7", "param8", "param9", "param10", "param11", "param12", "param13", "param14", "param15",
    "param16", "param17", "param18", "param19", "param20",
];

/// The shared progress slot contains one value for each numbered OUT argument.
pub const PARAMETER_COUNT: usize = NAMES.len() - 4;

pub const OIDS: &[i64] = &{
    let mut fields = [OperandType::Int8 as i64; NAMES.len()];
    fields[0] = OperandType::Text as i64;
    fields[1] = OperandType::Int4 as i64;
    fields[2] = OperandType::Oid as i64;
    fields[3] = OperandType::Oid as i64;
    fields
};

pub const ROUTINE: BuiltinRoutineIdentity = BuiltinRoutineIdentity {
    oid: 3318,
    name: "pg_stat_get_progress_info",
    kind: 'f',
    argument_types: OIDS.split_at(1).0,
};

pub static OUTPUT_TYPES: std::sync::LazyLock<[ColumnType; 3 + PARAMETER_COUNT]> =
    std::sync::LazyLock::new(|| {
        let output = &OIDS[ROUTINE.argument_types.len()..];
        std::array::from_fn(|index| {
            let oid = u32::try_from(output[index]).expect("bootstrap type OID");
            super::type_metadata::builtin_scalar_type(oid)
                .expect("backend progress output type")
                .clone()
        })
    });

pub const MODES: &[&str] = &{
    let mut modes = ["o"; NAMES.len()];
    modes[0] = "i";
    modes
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgressCommand {
    Vacuum,
    Analyze,
    Cluster,
    CreateIndex,
    BaseBackup,
    Copy,
}

impl ProgressCommand {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Vacuum => "VACUUM",
            Self::Analyze => "ANALYZE",
            Self::Cluster => "CLUSTER",
            Self::CreateIndex => "CREATE INDEX",
            Self::BaseBackup => "BASEBACKUP",
            Self::Copy => "COPY",
        }
    }

    /// Interpret the SQL function's text argument at its input boundary.
    pub fn parse(name: &str) -> Result<Self, SQLError> {
        [
            Self::Vacuum,
            Self::Analyze,
            Self::Cluster,
            Self::CreateIndex,
            Self::BaseBackup,
            Self::Copy,
        ]
        .into_iter()
        .find(|command| name.eq_ignore_ascii_case(command.name()))
        .ok_or_else(|| SQLError::Routine {
            sqlstate: "22023".into(),
            message: format!("invalid command name: \"{name}\""),
        })
    }
}
