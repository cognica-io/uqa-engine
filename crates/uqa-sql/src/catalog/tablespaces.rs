//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Tablespace identities created by `PostgreSQL`'s bootstrap catalog.

pub const DEFAULT_TABLESPACE: u32 = 1663;
pub const GLOBAL_TABLESPACE: u32 = 1664;
pub const BOOTSTRAP_TABLESPACES: [(u32, &str); 2] = [
    (DEFAULT_TABLESPACE, "pg_default"),
    (GLOBAL_TABLESPACE, "pg_global"),
];
