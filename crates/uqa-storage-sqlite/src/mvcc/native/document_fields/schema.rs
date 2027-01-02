//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The directory is an accelerator, never a new image or MVCC record family.
//! Every replacement or removal invalidates the old ranges before publication.

use super::{
    invalid, publish, Connection, PhysicalResult, StorageReadControl, VersionError, MIN_BODY_BYTES,
};
use crate::{mvcc::schema, read_control::payload_length};

pub(in crate::mvcc::native) const TABLE: &str = "_document_field_spans";
const DEFINITION: &str = "CREATE TABLE _document_field_spans (table_name TEXT NOT NULL, doc_id INTEGER NOT NULL, spans BLOB NOT NULL, PRIMARY KEY(table_name, doc_id)) WITHOUT ROWID";

fn definitions() -> impl Iterator<Item = (String, String)> {
    std::iter::once((TABLE.to_owned(), DEFINITION.to_owned()))
        .chain(["INSERT", "DELETE", "UPDATE"].map(|action| schema::trigger(TABLE, action)))
        .chain([("remove","DELETE"),("replace","UPDATE OF table_name, doc_id, body")].map(|(action,event)| {
            let name = format!("{TABLE}_{action}");
            let sql = format!("CREATE TRIGGER {name} AFTER {event} ON _documents BEGIN DELETE FROM {TABLE} WHERE table_name = OLD.table_name AND doc_id = OLD.doc_id; END");
            (name,sql)
        }))
}

pub(in crate::mvcc::native) fn install(connection: &Connection) -> PhysicalResult<()> {
    for (name, sql) in definitions() {
        match schema::definition_matches(connection, &name, &sql)? {
            Some(true) => (),
            Some(false) => return Err(invalid("changed document field directory schema").into()),
            None => connection.execute_batch(&sql)?,
        }
    }
    connection.execute("DELETE FROM _document_field_spans", [])?;
    Ok(())
}

pub(in crate::mvcc::native) fn validate(connection: &Connection) -> PhysicalResult<()> {
    for (name, sql) in definitions() {
        if schema::definition_matches(connection, &name, &sql)? != Some(true) {
            return Err(invalid("missing or changed document field directory schema").into());
        }
    }
    Ok(())
}

/// The prior mapping keeps the exact same logical records. Index one body
/// at a time in the upgrade transaction. A row too large for the available
/// scratch space remains on the original reader.
pub(in crate::mvcc::native) fn upgrade(
    connection: &Connection,
    control: &StorageReadControl,
) -> PhysicalResult<()> {
    install(connection)?;
    let mut headers = connection.prepare(
        "SELECT rowid, octet_length(table_name), octet_length(body) FROM _documents WHERE octet_length(body) >= ?1"
    )?;
    let mut read =
        connection.prepare("SELECT table_name, doc_id, body FROM _documents WHERE rowid = ?1")?;
    let mut rows = headers.query([MIN_BODY_BYTES])?;
    while let Some(header) = rows.next()? {
        control.check().map_err(VersionError::from)?;
        let bytes = payload_length(header.get(1)?)?.saturating_add(payload_length(header.get(2)?)?);
        let Ok(_memory) = control.memory().reserve(bytes) else {
            continue;
        };
        let mut body = read.query([header.get::<_, i64>(0)?])?;
        let row = body
            .next()?
            .ok_or_else(|| invalid("missing document during field directory upgrade"))?;
        publish(
            connection,
            row.get_ref(0)?,
            row.get_ref(1)?,
            row.get_ref(2)?,
            control,
        )?;
    }
    Ok(())
}
