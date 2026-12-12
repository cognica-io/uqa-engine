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

impl Tablespace {
    pub fn require(name: &str) -> Result<Self, crate::SQLError> {
        tablespace(name).ok_or_else(|| crate::SQLError::Routine {
            sqlstate: "42704".into(),
            message: format!(r#"tablespace "{name}" does not exist"#),
        })
    }

    pub fn authorize_creation(
        self,
        can_create: impl FnOnce(Self) -> bool,
    ) -> Result<(), crate::SQLError> {
        if self.oid != DEFAULT_TABLESPACE && !can_create(self) {
            return Err(crate::SQLError::Routine {
                sqlstate: "42501".into(),
                message: format!("permission denied for tablespace {}", self.name),
            });
        }
        Ok(())
    }

    pub fn validate_local_storage(self) -> Result<(), crate::SQLError> {
        if self.oid == GLOBAL_TABLESPACE {
            return Err(crate::SQLError::Routine {
                sqlstate: "22023".into(),
                message: format!(
                    "only shared relations can be placed in {} tablespace",
                    self.name
                ),
            });
        }
        Ok(())
    }
}
