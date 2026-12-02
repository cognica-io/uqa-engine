//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database identities and descriptions installed by the bootstrap catalog.

pub struct BootstrapDatabase {
    pub oid: u32,
    pub name: &'static str,
    pub description: &'static str,
    pub is_template: bool,
    pub allows_connections: bool,
}

pub const CURRENT: BootstrapDatabase = BootstrapDatabase {
    oid: 5,
    name: "uqa",
    description: "default administrative connection database",
    is_template: false,
    allows_connections: true,
};

pub const BOOTSTRAP_DATABASES: &[BootstrapDatabase] = &[
    CURRENT,
    BootstrapDatabase {
        oid: 1,
        name: "template1",
        description: "default template for new databases",
        is_template: true,
        allows_connections: true,
    },
    BootstrapDatabase {
        oid: 4,
        name: "template0",
        description: "unmodifiable empty database",
        is_template: true,
        allows_connections: false,
    },
];
