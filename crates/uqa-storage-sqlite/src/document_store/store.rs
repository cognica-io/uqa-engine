//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Single-document reads, writes, patching, and scalar lookup.

use super::{
    blob_marker, decode_json_field_value, decode_legacy_document_body, delete_document_blob,
    document_id_from_sqlite, encode_document_blobs, encode_stored_value, hydrate_document_blobs,
    params, sqlite_doc_id, upsert_document_blob, BTreeMap, DocId, Document, DocumentMetadata,
    ManagedConnection, OptionalExtension, SQLiteDocumentStore, SQLiteResult, StorageBackendResult,
    StoredDocument, Value, DOCUMENT_BLOBS_TABLE,
};

impl SQLiteDocumentStore {
    pub fn new(conn: ManagedConnection, table: impl Into<String>) -> Self {
        Self::from_name(conn, table.into().into())
    }

    pub(crate) fn from_name(conn: ManagedConnection, table: uqa_storage::StorageName) -> Self {
        Self {
            conn,
            table,
            retained: None,
        }
    }

    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "a method item cannot satisfy the borrowed reader's higher-ranked lifetimes"
    )]
    pub fn max_doc_id(&self) -> StorageBackendResult<DocId> {
        if let Some(max) = self.read_native(|read| read.max_doc_id())? {
            return Ok(max);
        }
        Ok(self.conn.with(|c| {
            let id: Option<i64> = c
                .prepare_cached("SELECT MAX(doc_id) FROM _documents WHERE table_name = ?1")?
                .query_row(params![self.table.as_str()], |r| r.get(0))?;
            id.map_or(Ok(0), document_id_from_sqlite)
        })?)
    }

    /// `unused` names the namespace in which no document ever had `doc_id`. The legacy tables replace the row either way.
    pub(super) fn put_stored_inner(
        &self,
        doc_id: DocId,
        mut fields: impl Iterator<Item = (String, Value)>,
        metadata: DocumentMetadata,
        unused: Option<uqa_storage::document_store::identifiers::DocumentIdNamespace>,
    ) -> SQLiteResult<()> {
        if self
            .write_native(|read, batch| read.put(batch, doc_id, fields.by_ref(), metadata, unused))?
            .is_some()
        {
            return Ok(());
        }
        let sqlite_doc_id = sqlite_doc_id(doc_id)?;
        let (document, blobs) = encode_document_blobs(fields)?;
        let body = serde_json::to_string(&document)?;
        self.conn.with(|c| {
            c.prepare_cached(&format!(
                "DELETE FROM {DOCUMENT_BLOBS_TABLE}
                 WHERE table_name = ?1 AND doc_id = ?2"
            ))?
            .execute(params![self.table.as_str(), sqlite_doc_id])?;
            c.prepare_cached(
                "INSERT INTO _documents (table_name, doc_id, body, tuple_xmin, tuple_location, tuple_command_id, tuple_index_root)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (table_name, doc_id)
                 DO UPDATE SET body = excluded.body, tuple_xmin = excluded.tuple_xmin,
                               tuple_location = excluded.tuple_location,
                               tuple_command_id = excluded.tuple_command_id,
                               tuple_index_root = excluded.tuple_index_root",
            )?
            .execute(params![
                self.table.as_str(),
                sqlite_doc_id,
                body,
                metadata.tuple_xmin().map(i64::from),
                metadata
                    .tuple_location()
                    .map(uqa_storage::TupleLocation::to_le_bytes),
                metadata.tuple_command_id().map(i64::from),
                metadata.index_root_offset().map(i64::from),
            ])?;
            for (field, bytes) in blobs {
                c.prepare_cached(&format!(
                    "INSERT OR REPLACE INTO {DOCUMENT_BLOBS_TABLE}
                     (table_name, doc_id, field_name, bytes)
                     VALUES (?1, ?2, ?3, ?4)"
                ))?
                .execute(params![
                    self.table.as_str(),
                    sqlite_doc_id,
                    field,
                    bytes
                ])?;
            }
            Ok(())
        })
    }

    pub(super) fn get_inner(&self, doc_id: DocId) -> SQLiteResult<Option<Document>> {
        self.get_stored_inner(doc_id)
            .map(|document| document.map(StoredDocument::into_fields))
    }

    pub(super) fn get_stored_inner(&self, doc_id: DocId) -> SQLiteResult<Option<StoredDocument>> {
        if let Some(document) = self.read_native(|read| read.get_stored(doc_id))? {
            return Ok(document);
        }
        let sqlite_doc_id = sqlite_doc_id(doc_id)?;
        self.conn.with(|c| {
            let mut statement = c.prepare_cached(
                "SELECT body, tuple_xmin, tuple_location, tuple_command_id, tuple_index_root FROM _documents
                 WHERE table_name = ?1 AND doc_id = ?2",
            )?;
            let mut rows = statement.query(params![self.table.as_str(), sqlite_doc_id])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let mut document =
                decode_legacy_document_body(row.get_ref(0)?.as_str().map_err(|_| {
                    super::SQLiteError::StorageBackend("document body must be text".into())
                })?)?;
            let metadata = super::stored_metadata(
                row.get_ref(1)?,
                row.get_ref(2)?,
                row.get_ref(3)?,
                row.get_ref(4)?,
                &self.table,
                doc_id,
            )?;
            hydrate_document_blobs(c, &self.table, doc_id, &mut document)?;
            Ok(Some(StoredDocument::with_metadata(document, metadata)))
        })
    }

    pub(super) fn get_field_inner(
        &self,
        doc_id: DocId,
        field: &str,
    ) -> SQLiteResult<Option<Value>> {
        if let Some(value) = self.read_native(|read| read.get_field(doc_id, field))? {
            return Ok(value);
        }
        let sqlite_doc_id = sqlite_doc_id(doc_id)?;
        let path = sqlite_json_path(field);
        self.conn.with(|c| {
            let row: Option<(Option<String>, String)> = c
                .prepare_cached(
                    "SELECT json_type(body, ?3), json_quote(json_extract(body, ?3))
                     FROM _documents
                     WHERE table_name = ?1 AND doc_id = ?2",
                )?
                .query_row(params![self.table.as_str(), sqlite_doc_id, path], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            let Some((json_type, json_text)) = row else {
                return Ok(None);
            };
            decode_json_field_value(c, &self.table, doc_id, field, json_type, &json_text)
        })
    }

    pub(super) fn find_doc_id_by_field_inner(
        &self,
        field: &str,
        value: &Value,
    ) -> SQLiteResult<Option<DocId>> {
        if let Some(id) = self.read_native(|read| read.find(field, value))? {
            return Ok(id);
        }
        let path = sqlite_json_path(field);
        match value {
            Value::Str(value) => self
                .conn
                .with(|c| find_doc_id_by_scalar(c, &self.table, &path, value)),
            Value::Int(value) => self
                .conn
                .with(|c| find_doc_id_by_scalar(c, &self.table, &path, value)),
            Value::Float(value) if value.is_finite() => self
                .conn
                .with(|c| find_doc_id_by_scalar(c, &self.table, &path, value)),
            Value::Bool(value) => self.conn.with(|c| {
                let json_type = if *value { "true" } else { "false" };
                let doc_id: Option<i64> = c
                    .query_row(
                        "SELECT doc_id FROM _documents
                         WHERE table_name = ?1 AND json_type(body, ?2) = ?3
                         ORDER BY doc_id LIMIT 1",
                        params![self.table.as_str(), path, json_type],
                        |r| r.get(0),
                    )
                    .optional()?;
                doc_id.map(document_id_from_sqlite).transpose()
            }),
            _ => {
                let doc_ids = self.conn.with(|c| {
                    let mut stmt = c.prepare_cached(
                        "SELECT doc_id FROM _documents
                         WHERE table_name = ?1 ORDER BY doc_id",
                    )?;
                    let rows =
                        stmt.query_map(params![self.table.as_str()], |row| row.get::<_, i64>(0))?;
                    let mut out = Vec::new();
                    for row in rows {
                        out.push(document_id_from_sqlite(row?)?);
                    }
                    Ok(out)
                })?;
                for doc_id in doc_ids {
                    if self.get_field_inner(doc_id, field)?.as_ref() == Some(value) {
                        return Ok(Some(doc_id));
                    }
                }
                Ok(None)
            }
        }
    }

    pub(super) fn patch_fields_inner(
        &self,
        doc_id: DocId,
        updates: &BTreeMap<String, Value>,
    ) -> SQLiteResult<bool> {
        if let Some(found) = self.write_native(|read, batch| read.patch(batch, doc_id, updates))? {
            return Ok(found);
        }
        if updates.is_empty() {
            return Ok(true);
        }
        let sqlite_doc_id = sqlite_doc_id(doc_id)?;
        self.conn.with(|c| {
            let exists: Option<i64> = c
                .prepare_cached(
                    "SELECT 1 FROM _documents
                     WHERE table_name = ?1 AND doc_id = ?2
                     LIMIT 1",
                )?
                .query_row(params![self.table.as_str(), sqlite_doc_id], |r| r.get(0))
                .optional()?;
            if exists.is_none() {
                return Ok(false);
            }

            for (field, value) in updates {
                let path = sqlite_json_path(field);
                match value {
                    Value::Null => {
                        delete_document_blob(c, &self.table, doc_id, field)?;
                        c.execute(
                            "UPDATE _documents SET body = json_remove(body, ?3)
                             WHERE table_name = ?1 AND doc_id = ?2",
                            params![self.table.as_str(), sqlite_doc_id, path],
                        )?;
                    }
                    Value::Bytes(bytes) => {
                        let marker = serde_json::to_string(&blob_marker(field.clone()))?;
                        c.execute(
                            "UPDATE _documents SET body = json_set(body, ?3, json(?4))
                             WHERE table_name = ?1 AND doc_id = ?2",
                            params![self.table.as_str(), sqlite_doc_id, path, marker],
                        )?;
                        upsert_document_blob(c, &self.table, doc_id, field, bytes)?;
                    }
                    other => {
                        let (stored, blob) = encode_stored_value(field, other.clone())?;
                        let json = serde_json::to_string(&stored)?;
                        c.execute(
                            "UPDATE _documents SET body = json_set(body, ?3, json(?4))
                             WHERE table_name = ?1 AND doc_id = ?2",
                            params![self.table.as_str(), sqlite_doc_id, path, json],
                        )?;
                        if let Some(bytes) = blob {
                            upsert_document_blob(c, &self.table, doc_id, field, &bytes)?;
                        } else {
                            delete_document_blob(c, &self.table, doc_id, field)?;
                        }
                    }
                }
            }
            Ok(true)
        })
    }
}

fn sqlite_json_path(field: &str) -> String {
    if field.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
        && field
            .chars()
            .next()
            .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
    {
        format!("$.{field}")
    } else {
        format!("$.{}", serde_json::Value::String(field.to_string()))
    }
}

fn find_doc_id_by_scalar<T: rusqlite::ToSql>(
    conn: &rusqlite::Connection,
    table: &str,
    path: &str,
    value: &T,
) -> SQLiteResult<Option<DocId>> {
    let doc_id: Option<i64> = conn
        .query_row(
            "SELECT doc_id FROM _documents
             WHERE table_name = ?1 AND json_extract(body, ?2) = ?3
             ORDER BY doc_id LIMIT 1",
            (table, path, value),
            |r| r.get(0),
        )
        .optional()?;
    doc_id.map(document_id_from_sqlite).transpose()
}
