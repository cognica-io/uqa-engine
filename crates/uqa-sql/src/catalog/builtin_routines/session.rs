//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar procedures that use the session's runtime parameters, random stream or database identity.

use super::{clock_and_case::routine, BuiltinRoutineCatalogEntry};
use crate::ast::FunctionBinding;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionFunction {
    CurrentUser,
    SessionUser,
    Version,
    Database,
    ReadSetting,
    WriteSetting,
    Seed,
}

macro_rules! session_routines {
    ($(($op:ident, $entry:expr)),+ $(,)?) => {
        pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[$($entry,)+];
        const OPERATIONS: &[(SessionFunction,BuiltinRoutineCatalogEntry)] = &[$((SessionFunction::$op,$entry),)+];
    }
}

session_routines! {
    (CurrentUser, routine(710,"getpgusername","s",19,&[],"current_user")),
    (CurrentUser, routine(745,"current_user","s",19,&[],"current_user")),
    (SessionUser, routine(746,"session_user","s",19,&[],"session_user")),
    (Database, routine(861,"current_database","s",19,&[],"current_database")),
    (Version,routine(89,"version","s",25,&[],"pgsql_version")),
    (ReadSetting, routine(2077,"current_setting","s",25,&[25],"show_config_by_name")),
    (ReadSetting, routine(3294,"current_setting","s",25,&[25,16],"show_config_by_name_missing_ok")),
    (WriteSetting, BuiltinRoutineCatalogEntry {strict:false,parallel:"u", ..routine(2078,"set_config","v",25,&[25,25,16],"set_config_by_name")}),
    (Seed,BuiltinRoutineCatalogEntry { parallel:"r", ..routine(1599,"setseed","v",2278,&[701],"setseed")}),
}

impl SessionFunction {
    pub(crate) fn signature(
        name: &str,
        binding: Option<&FunctionBinding>,
        arity: usize,
    ) -> Option<&'static (Self, BuiltinRoutineCatalogEntry)> {
        super::operation_for_call(
            name,
            binding,
            |oid| OPERATIONS.iter().find(|(_, entry)| entry.oid == oid),
            |name| {
                super::lookup_catalog_name(name, |local| {
                    OPERATIONS.iter().find(|(_, entry)| {
                        entry.name == local && entry.argument_types.len() == arity
                    })
                })
            },
        )
    }
}
