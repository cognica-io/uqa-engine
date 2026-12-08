//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The shared memory views project the OUT parameters of their `PostgreSQL` catalog functions.

use super::{operators::OperandType, security::builtin_routines::BuiltinRoutineIdentity};
use crate::ColumnType;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedMemoryView {
    Allocations,
    NUMA,
}

impl SharedMemoryView {
    pub const fn fields(self) -> &'static Fields {
        match self {
            Self::Allocations => &ALLOCATIONS,
            Self::NUMA => &NUMA,
        }
    }
}

pub struct Fields {
    pub routine: BuiltinRoutineIdentity,
    pub names: &'static [&'static str],
    pub types: &'static [ColumnType],
    pub oids: &'static [i64],
    pub modes: &'static [&'static str],
}

macro_rules! record {
    ($oid:literal, $function:literal; $($name:literal => $ty:ident($operand:ident)),+ $(,)?) => {{
        const NAMES: &[&str] = &[$($name),+];
        Fields {
            routine: BuiltinRoutineIdentity { oid: $oid, name: $function, kind: 'f', argument_types: &[] },
            names: NAMES,
            types: &[$(ColumnType::$ty),+],
            oids: &[$(OperandType::$operand as i64),+],
            modes: &["o"; NAMES.len()],
        }
    }};
}

pub const ALLOCATIONS: Fields = record!(5052, "pg_get_shmem_allocations";
    "name" => Text(Text),
    "off" => BigInteger(Int8),
    "size" => BigInteger(Int8),
    "allocated_size" => BigInteger(Int8),
);

pub const NUMA: Fields = record!(4100, "pg_get_shmem_allocations_numa";
    "name" => Text(Text),
    "numa_node" => Integer(Int4),
    "size" => BigInteger(Int8),
);

/// `initdb` grants access to these views and their underlying routines to `pg_read_all_stats`.
pub const READER: uqa_core::catalog_role::RoleIdentity =
    uqa_core::catalog_role::PredefinedRole::READ_ALL_STATS.identity;
