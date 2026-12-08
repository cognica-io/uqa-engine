//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Persist schema ownership and ACL metadata.

use super::super::super::{role_security, Catalog, Result, SchemaRow};
use uqa_core::catalog_role::INITIAL_ROLE_NAME;

pub(super) fn migrate(tx: &rusqlite::Connection) -> Result<()> {
    let columns = Catalog::table_columns(tx, "_schemas")?.unwrap_or_default();
    if !columns.contains_key("role_owner") {
        let default: String =
            tx.query_row("SELECT quote(?1)", [INITIAL_ROLE_NAME], |row| row.get(0))?;
        tx.execute_batch(&format!(
            "ALTER TABLE _schemas ADD COLUMN role_owner TEXT NOT NULL DEFAULT {default}"
        ))?;
    }
    if !columns.contains_key("acl_json") {
        tx.execute_batch("ALTER TABLE _schemas ADD COLUMN acl_json TEXT")?;
    }
    if !columns.contains_key("role_owner") {
        let public = SchemaRow::bootstrap("public");
        let (owner, acl) = role_security::encode_schema(&public)?;
        tx.execute(
            "UPDATE _schemas SET role_owner = ?1, acl_json = ?2 WHERE name = ?3 AND acl_json IS NULL",
            rusqlite::params![owner, acl, public.name()],
        )?;
    }
    Ok(())
}
