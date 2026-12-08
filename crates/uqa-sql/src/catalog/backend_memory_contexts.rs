//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Output fields of the `PostgreSQL` backend memory context procedure and view.

use super::{builtin_routines::BuiltinRoutineIdentity, operators::OperandType, type_metadata};
use crate::ColumnType;
use std::sync::LazyLock;
use uqa_core::memory::ProductionControl;

pub const ROUTINE: BuiltinRoutineIdentity = BuiltinRoutineIdentity {
    oid: 2282,
    name: "pg_get_backend_memory_contexts",
    kind: 'f',
    argument_types: &[],
};

macro_rules! columns {
    ($($name:literal => $oid:expr),+ $(,)?) => {
        pub const NAMES: &[&str] = &[$($name),+];
        pub const OIDS: &[i64; NAMES.len()] = &[$($oid),+];
    };
}

columns! {
    "name" => OperandType::Text as i64,
    "ident" => OperandType::Text as i64,
    "type" => OperandType::Text as i64,
    "level" => OperandType::Int4 as i64,
    "path" => type_metadata::INTEGER_ARRAY_OID,
    "total_bytes" => OperandType::Int8 as i64,
    "total_nblocks" => OperandType::Int8 as i64,
    "free_bytes" => OperandType::Int8 as i64,
    "free_chunks" => OperandType::Int8 as i64,
    "used_bytes" => OperandType::Int8 as i64,
}

pub const MODES: &[&str] = &["o"; NAMES.len()];
pub static TYPES: LazyLock<[ColumnType; NAMES.len()]> = LazyLock::new(|| {
    OIDS.map(|oid| {
        type_metadata::builtin_routine_type_with_control(
            u32::try_from(oid).expect("bootstrap type OID"),
            &ProductionControl::uncontrolled(),
        )
        .expect("bootstrap field type")
        .expect("known catalog type")
        .into_uncontrolled()
        .expect("static field type")
    })
});
