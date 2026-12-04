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

#[derive(Clone, Copy)]
pub struct Tablespace {
    pub oid: u32,
    pub name: &'static str,
    pub owner: uqa_core::catalog_role::RoleIdentity,
}

pub fn tablespaces() -> impl Iterator<Item = Tablespace> {
    BOOTSTRAP_TABLESPACES
        .into_iter()
        .map(|(oid, name)| Tablespace {
            oid,
            name,
            owner: uqa_core::catalog_role::RoleIdentity::BOOTSTRAP,
        })
}

/// Resolve a parsed name against the same catalog used to project `pg_tablespace`.
pub fn tablespace(name: &str) -> Option<Tablespace> {
    tablespaces().find(|space| space.name == name)
}
