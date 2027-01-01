//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Complete `DocumentStore` query, mutation, iteration, and snapshot contract.

use super::{
    allocation_error, blob_marker_info, chunk_bind_values, decode_legacy_document_body,
    doc_id_in_placeholders, document_id_from_sqlite, hydrate_document_blobs,
    load_marked_document_blob, params, read_doc_id, should_probe_doc_ids, sorted_unique_doc_ids,
    sqlite_doc_id, take_requested_field, Arc, BTreeMap, DocId, Document, DocumentMetadata,
    DocumentStore, OptionalExtension, SQLiteDocumentStore, SQLiteError, SQLiteResult,
    StorageBackendResult, StoredDocument, Value, DOCUMENT_BLOBS_TABLE, DOC_ID_IN_CHUNK,
};

impl DocumentStore for SQLiteDocumentStore {
    fn scan_ids_follow_tuple_order(
        &self,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<bool> {
        control.check()?;
        Ok(self
            .read_native_with_control(Some(control), super::native::scan_ids_follow_tuple_order)?
            .unwrap_or(false))
    }

    fn retain_point_reads(
        &self,
        scope: &mut uqa_storage::mvcc::PrivateRecordReadScope,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<()> {
        control.check()?;
        match self.native_document_snapshot()? {
            Some(snapshot) => uqa_storage::key_value::KeyValueRead::retain_point_reads(
                &snapshot.record_read(),
                scope,
                control,
            ),
            None => Ok(()),
        }
    }

    fn put(&mut self, doc_id: DocId, document: Document) -> StorageBackendResult<()> {
        let mut fields = document.into_iter();
        if self
            .write_native(|read, batch| {
                read.put(
                    batch,
                    doc_id,
                    fields.by_ref(),
                    read.metadata(doc_id)?.unwrap_or_default(),
                    None,
                )
            })?
            .is_some()
        {
            return Ok(());
        }
        let metadata = self.get_metadata(doc_id)?.unwrap_or_default();
        self.put_stored_inner(doc_id, fields, metadata, None)?;
        Ok(())
    }

    fn get(&self, doc_id: DocId) -> StorageBackendResult<Option<Document>> {
        Ok(self.get_inner(doc_id)?)
    }

    fn put_stored(&mut self, doc_id: DocId, document: StoredDocument) -> StorageBackendResult<()> {
        let (fields, metadata) = document.into_parts();
        self.put_stored_inner(doc_id, fields.into_iter(), metadata, None)?;
        Ok(())
    }

    fn put_stored_unused(
        &mut self,
        doc_id: DocId,
        document: StoredDocument,
        namespace: uqa_storage::document_store::identifiers::DocumentIdNamespace,
    ) -> StorageBackendResult<()> {
        let (fields, metadata) = document.into_parts();
        self.put_stored_inner(doc_id, fields.into_iter(), metadata, Some(namespace))?;
        Ok(())
    }

    fn get_stored(&self, doc_id: DocId) -> StorageBackendResult<Option<StoredDocument>> {
        Ok(self.get_stored_inner(doc_id)?)
    }

    fn get_stored_many_controlled(
        &self,
        ids: &[DocId],
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<uqa_storage::RetainedDocumentPage> {
        Ok(self.read_rows_controlled(ids, control)?)
    }

    fn get_stored_many(
        &self,
        doc_ids: &[DocId],
    ) -> StorageBackendResult<BTreeMap<DocId, StoredDocument>> {
        if let Some(documents) = self.read_native(|read| read.stored_many(doc_ids))? {
            return Ok(documents);
        }
        let mut out = BTreeMap::new();
        if doc_ids.is_empty() {
            return Ok(out);
        }

        let decode_row = |connection: &rusqlite::Connection,
                          row: &rusqlite::Row<'_>|
         -> SQLiteResult<(DocId, StoredDocument)> {
            let doc_id = read_doc_id(row, 0)?;
            let body = row.get::<_, String>(1)?;
            let metadata = super::stored_metadata(
                row.get_ref(2)?,
                row.get_ref(3)?,
                row.get_ref(4)?,
                row.get_ref(5)?,
                &self.table,
                doc_id,
            )?;
            let mut fields = decode_legacy_document_body(&body)?;
            hydrate_document_blobs(connection, &self.table, doc_id, &mut fields)?;
            Ok((doc_id, StoredDocument::with_metadata(fields, metadata)))
        };

        let should_probe =
            doc_ids.len() <= DOC_ID_IN_CHUNK || should_probe_doc_ids(doc_ids.len(), self.len()?);
        if should_probe {
            let leading = [rusqlite::types::Value::Text(self.table.as_str().to_owned())];
            let sql = format!(
                "SELECT doc_id, body, tuple_xmin, tuple_location, tuple_command_id, tuple_index_root FROM _documents
                 WHERE table_name = ?1 AND doc_id IN ({})",
                doc_id_in_placeholders(2, DOC_ID_IN_CHUNK)?
            );
            self.conn.with(|connection| {
                for chunk in doc_ids.chunks(DOC_ID_IN_CHUNK) {
                    let mut statement = connection.prepare_cached(&sql)?;
                    let bind = chunk_bind_values(&leading, chunk)?;
                    let mut rows = statement.query(rusqlite::params_from_iter(bind))?;
                    while let Some(row) = rows.next()? {
                        let (doc_id, document) = decode_row(connection, row)?;
                        out.insert(doc_id, document);
                    }
                }
                Ok(())
            })?;
            return Ok(out);
        }

        let requested = sorted_unique_doc_ids(doc_ids)?;
        self.conn.with(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT doc_id, body, tuple_xmin, tuple_location, tuple_command_id, tuple_index_root FROM _documents
                 WHERE table_name = ?1
                 ORDER BY doc_id",
            )?;
            let mut rows = statement.query(params![self.table.as_str()])?;
            while let Some(row) = rows.next()? {
                let doc_id = read_doc_id(row, 0)?;
                if requested.binary_search(&doc_id).is_err() {
                    continue;
                }
                let (doc_id, document) = decode_row(connection, row)?;
                out.insert(doc_id, document);
            }
            Ok(())
        })?;
        Ok(out)
    }

    fn get_metadata(&self, doc_id: DocId) -> StorageBackendResult<Option<DocumentMetadata>> {
        if let Some(metadata) = self.read_native(|read| read.metadata(doc_id))? {
            return Ok(metadata);
        }
        let sqlite_doc_id = sqlite_doc_id(doc_id)?;
        Ok(self.conn.with(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT tuple_xmin, tuple_location, tuple_command_id, tuple_index_root FROM _documents
                 WHERE table_name = ?1 AND doc_id = ?2",
            )?;
            let mut rows = statement.query(params![self.table.as_str(), sqlite_doc_id])?;
            rows.next()?
                .map(|row| {
                    super::stored_metadata(
                        row.get_ref(0)?,
                        row.get_ref(1)?,
                        row.get_ref(2)?,
                        row.get_ref(3)?,
                        &self.table,
                        doc_id,
                    )
                })
                .transpose()
        })?)
    }

    fn migrate_tuple_location(
        &mut self,
        id: DocId,
        _read: uqa_storage::document_store::TupleMigrationRead,
        cursor: Option<&mut uqa_storage::document_store::TupleLocationCursor>,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_storage::document_store::TupleMigrationRow>> {
        control.check()?;
        let Some(cursor) = cursor else {
            if let Some(header) =
                self.read_native_with_control(Some(control), |read| read.metadata(id))?
            {
                return Ok(header.map(Into::into));
            }
            return Ok(self.get_metadata(id)?.map(Into::into));
        };
        if let Some(header) =
            self.write_native(|read, batch| read.restore_location(batch, id, cursor, control))?
        {
            return Ok(header.map(Into::into));
        }
        // The serialized catalog transaction owns this physical row for both passes.
        let Some(metadata) = self.get_metadata(id)? else {
            return Ok(None);
        };
        if metadata.tuple_location().is_some() {
            return Ok(Some(metadata.into()));
        }
        let metadata = cursor.restore_metadata(metadata)?;
        let location = metadata
            .tuple_location()
            .expect("restored location")
            .to_le_bytes();
        let changed = self.conn.with(|connection| {
            Ok(connection.prepare_cached(
                "UPDATE _documents SET tuple_location = ?3 WHERE table_name = ?1 AND doc_id = ?2 AND tuple_location IS NULL",
            )?.execute(params![self.table.as_str(), sqlite_doc_id(id)?, &location])?)
        })?;
        Ok((changed == 1).then_some(metadata.into()))
    }

    fn contains_doc_id(&self, doc_id: DocId) -> StorageBackendResult<bool> {
        if let Some(found) = self.read_native(|read| read.contains(doc_id))? {
            return Ok(found);
        }
        let sqlite_doc_id = sqlite_doc_id(doc_id)?;
        Ok(self.conn.with(|c| {
            let found: Option<i64> = c
                .prepare_cached(
                    "SELECT 1 FROM _documents
                         WHERE table_name = ?1 AND doc_id = ?2
                         LIMIT 1",
                )?
                .query_row(params![self.table.as_str(), sqlite_doc_id], |r| r.get(0))
                .optional()?;
            Ok(found.is_some())
        })?)
    }

    fn get_field(
        &self,
        doc_id: DocId,
        field: &str,
    ) -> StorageBackendResult<Option<uqa_core::Value>> {
        Ok(self.get_field_inner(doc_id, field)?)
    }

    fn find_doc_id_by_field(
        &self,
        field: &str,
        value: &Value,
    ) -> StorageBackendResult<Option<DocId>> {
        Ok(self.find_doc_id_by_field_inner(field, value)?)
    }

    fn has_value(&self, field: &str, value: &Value) -> StorageBackendResult<bool> {
        if let Some(found) = self.read_native(|read| read.find(field, value))? {
            return Ok(found.is_some());
        }
        for id in self.doc_ids()? {
            if self.get_field(id, field)?.as_ref() == Some(value) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn find_doc_id_by_fields(
        &self,
        fields: &[String],
        values: &[Value],
    ) -> StorageBackendResult<Option<DocId>> {
        if let Some(found) = self.read_native(|read| read.find_fields(fields, values))? {
            return Ok(found);
        }
        if fields.is_empty() || fields.len() != values.len() {
            return Ok(None);
        }
        for id in self.doc_ids()? {
            let mut matches = true;
            for (field, value) in fields.iter().zip(values) {
                if self.get_field(id, field)?.unwrap_or(Value::Null) != *value {
                    matches = false;
                    break;
                }
            }
            if matches {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    fn for_each_fields_multi_ref(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> StorageBackendResult<()> {
        self.for_each_fields_multi_ref_with_presence(doc_ids, fields, &mut |id, _, values| {
            visitor(id, values)
        })
    }

    fn for_each_fields_multi(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, Vec<Value>) -> bool,
    ) -> StorageBackendResult<()> {
        self.for_each_fields_multi_ref_with_presence(doc_ids, fields, &mut |id, _, values| {
            visitor(id, values.iter().map(|value| (*value).clone()).collect())
        })
    }

    fn for_each_fields_multi_ref_with_presence(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) -> StorageBackendResult<()> {
        if self
            .read_native(|read| read.visit_projection(doc_ids, fields, visitor))?
            .is_some()
        {
            return Ok(());
        }
        let snapshot = self.snapshot()?;
        if fields.is_empty() {
            for &id in doc_ids {
                if !visitor(id, snapshot.contains_doc_id(id)?, &[]) {
                    break;
                }
            }
        } else {
            let projected = snapshot.get_fields_multi(doc_ids, fields)?;
            let missing = vec![&Value::Null; fields.len()];
            for &id in doc_ids {
                let keep_going = match projected.get(&id) {
                    Some(values) => visitor(id, true, &values.iter().collect::<Vec<_>>()),
                    None => visitor(id, false, &missing),
                };
                if !keep_going {
                    break;
                }
            }
        }
        Ok(())
    }

    fn field_presence_controlled(
        &self,
        ids: &[DocId],
        fields: &[&str],
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<uqa_core::memory::BudgetedVec<bool>> {
        control.check()?;
        let mut present = uqa_core::memory::BudgetedVec::new(control.memory());
        if fields.is_empty() {
            return Ok(present);
        }
        // Existence depends on body keys, so metadata reads never hydrate value BLOBs.
        let rows = self.read_projected_rows_controlled(ids, Some(&[]), control)?;
        for row in rows.iter() {
            for field in fields {
                control.check()?;
                present.push(
                    row.as_ref()
                        .is_some_and(|row| row.fields().contains_key(*field)),
                )?;
            }
        }
        control.check()?;
        Ok(present)
    }

    fn iter_all(&self) -> StorageBackendResult<Box<dyn Iterator<Item = (DocId, Document)> + '_>> {
        let snapshot = self.snapshot()?;
        let mut rows = Vec::new();
        for id in snapshot.doc_ids()? {
            if let Some(document) = snapshot.get(id)? {
                rows.push((id, document));
            }
        }
        Ok(Box::new(rows.into_iter()))
    }

    fn get_fields_bulk(
        &self,
        doc_ids: &[DocId],
        field: &str,
    ) -> StorageBackendResult<BTreeMap<DocId, Value>> {
        if let Some(values) = self.read_native(|read| read.fields_bulk(doc_ids, field))? {
            return Ok(values);
        }
        let mut out: BTreeMap<DocId, Value> = doc_ids
            .iter()
            .copied()
            .map(|doc_id| (doc_id, Value::Null))
            .collect();
        if doc_ids.is_empty() {
            return Ok(out);
        }
        // Fetch the document body and extract the field in Rust: one
        // JSON parse per row. Extracting through `json_type` +
        // `json_extract` made `SQLite` parse the same body twice per
        // requested field.
        let mut decode_row = |c: &rusqlite::Connection,
                              row: &rusqlite::Row<'_>|
         -> SQLiteResult<()> {
            let doc_id = read_doc_id(row, 0)?;
            let body = row.get::<_, String>(1)?;
            let mut document = decode_legacy_document_body(&body)?;
            if let Some(value) = take_requested_field(c, &self.table, doc_id, &mut document, field)?
            {
                out.insert(doc_id, value);
            }
            Ok(())
        };

        // Selective requests probe by id; wide requests (half the
        // table or more) sequential-scan once instead of issuing many
        // B-tree probes.
        let should_probe =
            doc_ids.len() <= DOC_ID_IN_CHUNK || should_probe_doc_ids(doc_ids.len(), self.len()?);
        if should_probe {
            let leading = [rusqlite::types::Value::Text(self.table.as_str().to_owned())];
            let sql = format!(
                "SELECT doc_id, body FROM _documents
                 WHERE table_name = ?1 AND doc_id IN ({})",
                doc_id_in_placeholders(2, DOC_ID_IN_CHUNK)?
            );
            self.conn.with(|c| {
                for chunk in doc_ids.chunks(DOC_ID_IN_CHUNK) {
                    let mut stmt = c.prepare_cached(&sql)?;
                    let bind = chunk_bind_values(&leading, chunk)?;
                    let mut rows = stmt.query(rusqlite::params_from_iter(bind))?;
                    while let Some(row) = rows.next()? {
                        decode_row(c, row)?;
                    }
                }
                Ok(())
            })?;
            return Ok(out);
        }

        let requested = sorted_unique_doc_ids(doc_ids)?;
        self.conn.with(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT doc_id, body FROM _documents
                 WHERE table_name = ?1
                 ORDER BY doc_id",
            )?;
            let mut rows = stmt.query(params![self.table.as_str()])?;
            while let Some(row) = rows.next()? {
                let doc_id = read_doc_id(row, 0)?;
                if requested.binary_search(&doc_id).is_err() {
                    continue;
                }
                decode_row(c, row)?;
            }
            Ok(())
        })?;
        Ok(out)
    }

    fn get_fields_multi(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
    ) -> StorageBackendResult<BTreeMap<DocId, Vec<Value>>> {
        if let Some(values) = self.read_native(|read| read.fields_multi(doc_ids, fields))? {
            return Ok(values);
        }
        let mut out: BTreeMap<DocId, Vec<Value>> = BTreeMap::new();
        if doc_ids.is_empty() || fields.is_empty() {
            return Ok(out);
        }
        // Fetch the document body and extract every requested field in
        // Rust: one JSON parse per row, however many fields the caller
        // asked for. The previous `json_type` + `json_extract` pair per
        // field made `SQLite` parse the same body twice per field.
        let decode_row = |c: &rusqlite::Connection,
                          row: &rusqlite::Row<'_>|
         -> SQLiteResult<(DocId, Vec<Value>)> {
            let doc_id = read_doc_id(row, 0)?;
            let body = row.get::<_, String>(1)?;
            let document = decode_legacy_document_body(&body)?;
            let mut values = Vec::new();
            values
                .try_reserve_exact(fields.len())
                .map_err(|error| allocation_error("multi-field document values", error))?;
            for field in fields {
                let mut value = document.get(*field).cloned().unwrap_or(Value::Null);
                if let Some(marker) = blob_marker_info(&value) {
                    if let Some(decoded) =
                        load_marked_document_blob(c, &self.table, doc_id, field, &marker)?
                    {
                        value = decoded;
                    }
                }
                values.push(value);
            }
            Ok((doc_id, values))
        };

        let should_probe =
            doc_ids.len() <= DOC_ID_IN_CHUNK || should_probe_doc_ids(doc_ids.len(), self.len()?);
        if should_probe {
            let leading = [rusqlite::types::Value::Text(self.table.as_str().to_owned())];
            let sql = format!(
                "SELECT doc_id, body FROM _documents
                 WHERE table_name = ?1 AND doc_id IN ({})",
                doc_id_in_placeholders(2, DOC_ID_IN_CHUNK)?
            );
            self.conn.with(|c| {
                for chunk in doc_ids.chunks(DOC_ID_IN_CHUNK) {
                    let mut stmt = c.prepare_cached(&sql)?;
                    let bind = chunk_bind_values(&leading, chunk)?;
                    let mut rows = stmt.query(rusqlite::params_from_iter(bind))?;
                    while let Some(row) = rows.next()? {
                        let (doc_id, values) = decode_row(c, row)?;
                        out.insert(doc_id, values);
                    }
                }
                Ok(())
            })?;
            return Ok(out);
        }

        let requested = sorted_unique_doc_ids(doc_ids)?;
        self.conn.with(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT doc_id, body FROM _documents
                 WHERE table_name = ?1
                 ORDER BY doc_id",
            )?;
            let mut rows = stmt.query(params![self.table.as_str()])?;
            while let Some(row) = rows.next()? {
                let doc_id = read_doc_id(row, 0)?;
                if requested.binary_search(&doc_id).is_err() {
                    continue;
                }
                let (doc_id, values) = decode_row(c, row)?;
                out.insert(doc_id, values);
            }
            Ok(())
        })?;
        Ok(out)
    }

    fn get_many(&self, doc_ids: &[DocId]) -> StorageBackendResult<BTreeMap<DocId, Document>> {
        self.get_stored_many(doc_ids).map(|documents| {
            documents
                .into_iter()
                .map(|(doc_id, document)| (doc_id, document.into_fields()))
                .collect()
        })
    }

    fn patch_fields(
        &mut self,
        doc_id: DocId,
        updates: &BTreeMap<String, Value>,
    ) -> StorageBackendResult<bool> {
        Ok(self.patch_fields_inner(doc_id, updates)?)
    }

    fn delete(&mut self, doc_id: DocId) -> StorageBackendResult<()> {
        if self
            .write_native(|read, batch| read.delete(batch, doc_id))?
            .is_some()
        {
            return Ok(());
        }
        let sqlite_doc_id = sqlite_doc_id(doc_id)?;
        self.conn.with(|c| {
            c.prepare_cached(&format!(
                "DELETE FROM {DOCUMENT_BLOBS_TABLE}
                 WHERE table_name = ?1 AND doc_id = ?2"
            ))?
            .execute(params![self.table.as_str(), sqlite_doc_id])?;
            c.prepare_cached("DELETE FROM _documents WHERE table_name = ?1 AND doc_id = ?2")?
                .execute(params![self.table.as_str(), sqlite_doc_id])?;
            Ok(())
        })?;
        Ok(())
    }

    fn clear(&mut self) -> StorageBackendResult<()> {
        if self
            .write_native(|read, batch| read.clear(batch))?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|c| {
            c.execute(
                &format!("DELETE FROM {DOCUMENT_BLOBS_TABLE} WHERE table_name = ?1"),
                params![self.table.as_str()],
            )?;
            c.execute(
                "DELETE FROM _documents WHERE table_name = ?1",
                params![self.table.as_str()],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    fn doc_ids(&self) -> StorageBackendResult<Vec<DocId>> {
        if let Some(ids) = self.read_native(|read| read.ids(None, usize::MAX))? {
            return Ok(ids);
        }
        Ok(self.conn.with(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT doc_id FROM _documents WHERE table_name = ?1 ORDER BY doc_id",
            )?;
            let rows = stmt.query_map(params![self.table.as_str()], |r| r.get::<_, i64>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(document_id_from_sqlite(row?)?);
            }
            Ok(out)
        })?)
    }

    fn next_doc_id(&self, after: Option<DocId>) -> StorageBackendResult<Option<DocId>> {
        if let Some(ids) = self.read_native(|read| read.ids(after, 1))? {
            return Ok(ids.first().copied());
        }
        let after = after.map(sqlite_doc_id).transpose()?;
        Ok(self.conn.with(|connection| {
            let doc_id: Option<i64> = match after {
                Some(after) => connection
                    .prepare_cached(
                        "SELECT doc_id FROM _documents
                         WHERE table_name = ?1 AND doc_id > ?2
                         ORDER BY doc_id LIMIT 1",
                    )?
                    .query_row(params![self.table.as_str(), after], |row| {
                        row.get::<_, i64>(0)
                    })
                    .optional()?,
                None => connection
                    .prepare_cached(
                        "SELECT doc_id FROM _documents
                         WHERE table_name = ?1
                         ORDER BY doc_id LIMIT 1",
                    )?
                    .query_row(params![self.table.as_str()], |row| row.get::<_, i64>(0))
                    .optional()?,
            };
            doc_id.map(document_id_from_sqlite).transpose()
        })?)
    }

    fn next_doc_ids(&self, after: Option<DocId>, limit: usize) -> StorageBackendResult<Vec<DocId>> {
        if let Some(ids) = self.read_native(|read| read.ids(after, limit))? {
            return Ok(ids);
        }
        if limit == 0 {
            return Ok(Vec::new());
        }
        let after = after.map(sqlite_doc_id).transpose()?;
        let limit = i64::try_from(limit).map_err(|_| {
            SQLiteError::StorageBackend(format!(
                "document cursor limit {limit} is outside SQLite's integer range"
            ))
        })?;
        Ok(self.conn.with(|connection| {
            let mut out = Vec::new();
            if let Some(after) = after {
                let mut stmt = connection.prepare_cached(
                    "SELECT doc_id FROM _documents
                     WHERE table_name = ?1 AND doc_id > ?2
                     ORDER BY doc_id LIMIT ?3",
                )?;
                let rows = stmt.query_map(params![self.table.as_str(), after, limit], |row| {
                    row.get::<_, i64>(0)
                })?;
                for row in rows {
                    out.push(document_id_from_sqlite(row?)?);
                }
            } else {
                let mut stmt = connection.prepare_cached(
                    "SELECT doc_id FROM _documents
                     WHERE table_name = ?1
                     ORDER BY doc_id LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![self.table.as_str(), limit], |row| {
                    row.get::<_, i64>(0)
                })?;
                for row in rows {
                    out.push(document_id_from_sqlite(row?)?);
                }
            }
            Ok(out)
        })?)
    }

    fn next_doc_ids_controlled(
        &self,
        after: Option<DocId>,
        limit: usize,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<uqa_core::memory::BudgetedVec<DocId>> {
        Ok(self.read_ids_controlled(after, limit, control)?)
    }

    fn max_doc_id(&self) -> StorageBackendResult<DocId> {
        SQLiteDocumentStore::max_doc_id(self)
    }

    fn begin_max_doc_id_input(
        &self,
        maximum_key_bytes: usize,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<uqa_storage::document_store::maximum::MaximumDocIdInput> {
        super::native::maximum::begin(self, maximum_key_bytes, control)
    }

    fn for_each_next_fields(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        if !fields.is_empty() {
            return Ok(None);
        }
        Ok(self.read_native(|read| read.visit_next_ids(after, limit, visitor))?)
    }

    fn for_each_next_fields_borrowed(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        Ok(self.read_native(|read| read.visit_borrowed_fields(after, limit, fields, visitor))?)
    }

    fn for_each_fields_multi_borrowed(
        &self,
        ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        if fields.is_empty() {
            return Ok(None);
        }
        Ok(self.read_native(|read| read.visit_borrowed_points(ids, fields, visitor))?)
    }

    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "a method item cannot satisfy the borrowed reader's higher-ranked lifetimes"
    )]
    fn len(&self) -> StorageBackendResult<usize> {
        if let Some(count) = self.read_native(|read| read.len())? {
            return Ok(count);
        }
        Ok(self.conn.with(|c| {
            let n: i64 = c
                .prepare_cached("SELECT COUNT(*) FROM _documents WHERE table_name = ?1")?
                .query_row(params![self.table.as_str()], |r| r.get(0))?;
            usize::try_from(n).map_err(|_| {
                SQLiteError::StorageBackend(format!(
                    "document count {n} is outside the addressable range"
                ))
            })
        })?)
    }

    fn snapshot(&self) -> StorageBackendResult<Arc<dyn DocumentStore>> {
        let mut snapshot = self.clone();
        if snapshot.retained.is_none() {
            snapshot.retained = self.conn.native_snapshot()?;
        }
        Ok(Arc::new(snapshot))
    }
}
