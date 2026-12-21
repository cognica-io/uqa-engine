//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database identities and descriptions installed by the bootstrap catalog.

use super::collations::CollationLocale;

/// The database's libc categories govern the default text search parser.
/// Its builtin provider governs collation and dictionary case mapping.
pub const LC_COLLATE: &str = "C";
pub const LC_CTYPE: &str = "C";
pub const PROVIDER_LOCALE: &str = super::collations::PG_UNICODE_FAST;
pub const LOCALE: CollationLocale<&str> = CollationLocale::Builtin(PROVIDER_LOCALE);
pub const LIBC_LOCALE: CollationLocale<&str> = CollationLocale::Libc {
    collate: LC_COLLATE,
    ctype: LC_CTYPE,
};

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
