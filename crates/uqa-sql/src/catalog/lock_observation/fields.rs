//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One declaration supplies the procedure's OUT arguments and the view's row descriptor.

use crate::catalog::builtin_routines::BuiltinRoutineIdentity;
use crate::ColumnType;

pub struct Fields {
    pub routine: BuiltinRoutineIdentity,
    pub names: &'static [&'static str],
    pub types: &'static [ColumnType],
    pub oids: &'static [i64],
    pub modes: &'static [&'static str],
}

macro_rules! record {
    ($oid:literal, $function:literal; $($name:literal => $ty:ident($operand:ident)),+ $(,)?) => {{
        use $crate::catalog::{builtin_routines::BuiltinRoutineIdentity, operators::OperandType};
        const NAMES: &[&str] = &[$($name),+];
        $crate::catalog::lock_observation::fields::Fields {
            routine: BuiltinRoutineIdentity { oid: $oid, name: $function, kind: 'f', argument_types: &[] },
            names: NAMES,
            types: &[$($crate::ColumnType::$ty),+],
            oids: &[$(OperandType::$operand as i64),+],
            modes: &["o"; NAMES.len()],
        }
    }};
}
pub(in crate::catalog) use record;

pub const ACTIVE_IO: Fields = record!(6399, "pg_get_aios";
    "pid" => Integer(Int4),
    "io_id" => Integer(Int4),
    "io_generation" => BigInteger(Int8),
    "state" => Text(Text),
    "operation" => Text(Text),
    "off" => BigInteger(Int8),
    "length" => BigInteger(Int8),
    "target" => Text(Text),
    "handle_data_len" => SmallInteger(Int2),
    "raw_result" => Integer(Int4),
    "result" => Text(Text),
    "target_desc" => Text(Text),
    "f_sync" => Boolean(Bool),
    "f_localmem" => Boolean(Bool),
    "f_buffered" => Boolean(Bool),
);
