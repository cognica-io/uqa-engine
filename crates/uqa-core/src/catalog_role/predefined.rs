//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Role identities and initial attributes from `PostgreSQL` 18.4's `src/include/catalog/pg_authid.dat`.
//! The embedded database supplies the bootstrap login name in the same position as initdb.

use super::{RoleAttribute, RoleIdentity};

pub const INITIAL_ROLE_NAME: &str = "uqa";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PredefinedRole {
    pub identity: RoleIdentity,
    pub name: &'static str,
    pub attributes: &'static [RoleAttribute],
    pub connection_limit: i32,
}

impl PredefinedRole {
    // Preserve the installed bootstrap incarnation and use its namespace for the other pinned OIDs.
    const fn identity(oid: u32) -> RoleIdentity {
        let mut object_id = *b"UQA:role00000000";
        let mut remaining = oid;
        let mut index = object_id.len();
        while remaining > 0 {
            index -= 1;
            object_id[index] = b'0' + (remaining % 10) as u8;
            remaining /= 10;
        }
        RoleIdentity {
            oid: oid as i64,
            object_id,
        }
    }
}

macro_rules! declare_roles {
    ($( $symbol:ident, $oid:literal, $name:expr, [$($attribute:ident),*], $limit:expr; )+) => {
        impl PredefinedRole {
            $(pub const $symbol: Self = Self {
                identity: Self::identity($oid),
                name: $name,
                attributes: &[$(RoleAttribute::$attribute),*],
                connection_limit: $limit,
            };)+
            pub const ALL: &'static [Self] = &[$(Self::$symbol),+];
        }
    };
}

declare_roles! {
    BOOTSTRAP, 10, INITIAL_ROLE_NAME, [Superuser, Inherit, CreateRole, CreateDatabase, Login, Replication, BypassRLS], -1;
    DATABASE_OWNER, 6171, "pg_database_owner", [Inherit], -1;
    READ_ALL_DATA, 6181, "pg_read_all_data", [Inherit], -1;
    WRITE_ALL_DATA, 6182, "pg_write_all_data", [Inherit], -1;
    MONITOR, 3373, "pg_monitor", [Inherit], -1;
    READ_ALL_SETTINGS, 3374, "pg_read_all_settings", [Inherit], -1;
    READ_ALL_STATS, 3375, "pg_read_all_stats", [Inherit], -1;
    STAT_SCAN_TABLES, 3377, "pg_stat_scan_tables", [Inherit], -1;
    READ_SERVER_FILES, 4569, "pg_read_server_files", [Inherit], -1;
    WRITE_SERVER_FILES, 4570, "pg_write_server_files", [Inherit], -1;
    EXECUTE_SERVER_PROGRAM, 4571, "pg_execute_server_program", [Inherit], -1;
    SIGNAL_BACKEND, 4200, "pg_signal_backend", [Inherit], -1;
    CHECKPOINT, 4544, "pg_checkpoint", [Inherit], -1;
    MAINTAIN, 6337, "pg_maintain", [Inherit], -1;
    USE_RESERVED_CONNECTIONS, 4550, "pg_use_reserved_connections", [Inherit], -1;
    CREATE_SUBSCRIPTION, 6304, "pg_create_subscription", [Inherit], -1;
    SIGNAL_AUTOVACUUM_WORKER, 6392, "pg_signal_autovacuum_worker", [Inherit], -1;
}
