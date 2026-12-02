//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The output parameters of `pg_lock_status()` are also the columns of `pg_locks`.

use crate::catalog::security::builtin_routines::BuiltinRoutineIdentity;
use crate::ColumnType;

pub const ROUTINE: BuiltinRoutineIdentity = BuiltinRoutineIdentity {
    oid: 1371,
    name: "pg_lock_status",
    kind: 'f',
    argument_types: &[],
};

macro_rules! lock_columns {
    ($($name:literal => $ty:ident($oid:literal)),+ $(,)?) => {
        pub const NAMES: &[&str] = &[$($name),+];
        pub const TYPES: &[ColumnType] = &[$(ColumnType::$ty),+];
        pub const OIDS: &[i64] = &[$($oid),+];
    };
}

lock_columns! {
    "locktype" => Text(25),
    "database" => Oid(26),
    "relation" => Oid(26),
    "page" => Integer(23),
    "tuple" => SmallInteger(21),
    "virtualxid" => Text(25),
    "transactionid" => Xid(28),
    "classid" => Oid(26),
    "objid" => Oid(26),
    "objsubid" => SmallInteger(21),
    "virtualtransaction" => Text(25),
    "pid" => Integer(23),
    "mode" => Text(25),
    "granted" => Boolean(16),
    "fastpath" => Boolean(16),
    "waitstart" => TimestampTz(1184),
}
