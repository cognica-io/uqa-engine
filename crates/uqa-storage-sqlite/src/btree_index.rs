//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Persistent backing for logical `btree` value indexes.
//!
//! Compact `(table, field, doc_id, value)` rows live in `SQLite`. Native sessions additionally maintain scalar/tuple equality keys and support certificates, allowing equality probes without hydrating the field. Other scans and legacy sessions hydrate an in-memory [`uqa_storage::BTreeIndex`]. Native publication maintains its projections in the same managed transaction as the document mutation.

use std::collections::BTreeMap;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use uqa_core::{
    ArrayValue, DecimalValue, DocId, EnumValue, LegacyVectorValue, TemporalValue, Value,
};

use super::{ManagedConnection, Result, SQLiteError};
use crate::value_index_key::SQLiteValueIndexKey;

pub(crate) mod coverage;
mod entries;
pub(crate) mod equality;
mod native;
mod order;
mod ordered;
pub(crate) mod probe;
pub(crate) use native::columns::change_column as change_native_column;
pub(crate) use native::delete_document as delete_native_document_entries;

fn encode_doc_id(doc_id: DocId) -> Result<i64> {
    i64::try_from(doc_id).map_err(|_| {
        SQLiteError::StorageBackend(format!(
            "document id {doc_id} does not fit in SQLite INTEGER"
        ))
    })
}

pub(crate) fn decode_doc_id(doc_id: i64) -> Result<DocId> {
    DocId::try_from(doc_id).map_err(|_| {
        SQLiteError::StorageBackend(format!(
            "invalid negative document id {doc_id} in persisted B-tree index"
        ))
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
enum StoredValue {
    Null,
    Void,
    Bool(bool),
    Int(i64),
    /// IEEE-754 bits preserve NaN payloads, infinities, and signed zero.
    Float(u64),
    Str(String),
    FixedChar(String),
    Bytes(Vec<u8>),
    Temporal(TemporalValue),
    Decimal(DecimalValue),
    Json(String),
    JsonB(String),
    Array(ArrayValue),
    LegacyVector(LegacyVectorValue),
    List(Vec<StoredValue>),
    Row(Vec<StoredValue>),
    TypedRow(uqa_core::RowValue),
    TypedRecord(uqa_core::RecordValue),
    Record(Vec<(String, StoredValue)>),
    Map(BTreeMap<String, StoredValue>),
    Enum(EnumValue),
    Datum(uqa_core::DatumValue),
    BitString(uqa_core::BitStringValue),
    TupleIdentifier(uqa_core::TupleIdentifier),
    LogSequenceNumber(uqa_core::LogSequenceNumber),
    Native(Value),
}

impl From<&Value> for StoredValue {
    fn from(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Void => Self::Void,
            Value::Bool(value) => Self::Bool(*value),
            Value::Int(value) => Self::Int(*value),
            Value::Float(value) => Self::Float(value.to_bits()),
            Value::Str(value) => Self::Str(value.clone()),
            Value::FixedChar(value) => Self::FixedChar(value.clone()),
            Value::Bytes(value) => Self::Bytes(value.clone()),
            Value::BitString(value) => Self::BitString(value.clone()),
            Value::Temporal(value) => Self::Temporal(value.clone()),
            Value::Decimal(value) => Self::Decimal(value.clone()),
            Value::Json(value) => Self::Json(value.clone()),
            Value::JsonB(value) => Self::JsonB(value.clone()),
            Value::Array(value) => Self::Array(value.clone()),
            Value::LegacyVector(value) => Self::LegacyVector(value.clone()),
            Value::List(values) => Self::List(values.iter().map(Self::from).collect()),
            Value::Row(values) if values.field_types().is_some() => Self::TypedRow(values.clone()),
            Value::Row(values) => Self::Row(values.iter().map(Self::from).collect()),
            Value::Record(fields) if fields.type_oid().is_some() => {
                Self::TypedRecord(fields.clone())
            }
            Value::Record(fields) => Self::Record(
                fields
                    .iter()
                    .map(|(name, value)| (name.clone(), Self::from(value)))
                    .collect(),
            ),
            Value::Map(values) => Self::Map(
                values
                    .iter()
                    .map(|(key, value)| (key.clone(), Self::from(value)))
                    .collect(),
            ),
            Value::Extension(_) => Self::Native(value.clone()),
            Value::Enum(value) => Self::Enum(value.clone()),
            Value::Datum(value) => Self::Datum(value.clone()),
            Value::TupleIdentifier(value) => Self::TupleIdentifier(*value),
            Value::LogSequenceNumber(value) => Self::LogSequenceNumber(*value),
        }
    }
}

impl StoredValue {
    fn into_value(self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Void => Value::Void,
            Self::Bool(value) => Value::Bool(value),
            Self::Int(value) => Value::Int(value),
            Self::Float(bits) => Value::Float(f64::from_bits(bits)),
            Self::Str(value) => Value::Str(value),
            Self::FixedChar(value) => Value::FixedChar(value),
            Self::Bytes(value) => Value::Bytes(value),
            Self::BitString(value) => Value::BitString(value),
            Self::Temporal(value) => Value::Temporal(value),
            Self::Decimal(value) => Value::Decimal(value),
            Self::Json(value) => Value::Json(value),
            Self::JsonB(value) => Value::JsonB(value),
            Self::Array(value) => Value::Array(value),
            Self::LegacyVector(value) => Value::LegacyVector(value),
            Self::List(values) => Value::List(values.into_iter().map(Self::into_value).collect()),
            Self::Row(values) => Value::Row(values.into_iter().map(Self::into_value).collect()),
            Self::TypedRow(value) => Value::Row(value),
            Self::TypedRecord(value) => Value::Record(value),
            Self::Record(fields) => Value::Record(
                fields
                    .into_iter()
                    .map(|(name, value)| (name, value.into_value()))
                    .collect::<Vec<_>>()
                    .into(),
            ),
            Self::Map(values) => Value::Map(
                values
                    .into_iter()
                    .map(|(key, value)| (key, value.into_value()))
                    .collect(),
            ),
            Self::Enum(value) => Value::Enum(value),
            Self::Datum(value) => Value::Datum(value),
            Self::TupleIdentifier(value) => Value::TupleIdentifier(value),
            Self::LogSequenceNumber(value) => Value::LogSequenceNumber(value),
            Self::Native(value) => value,
        }
    }
}

fn encode_value(value: &Value) -> Result<String> {
    Ok(serde_json::to_string(&StoredValue::from(value))?)
}

pub(crate) fn decode_value(encoded: &str) -> Result<Value> {
    Ok(serde_json::from_str::<StoredValue>(encoded)?.into_value())
}

#[derive(Clone)]
pub struct SQLiteBTreeIndexStore {
    conn: ManagedConnection,
}

impl SQLiteBTreeIndexStore {
    pub fn new(conn: ManagedConnection) -> Self {
        Self { conn }
    }

    /// Seek the persisted value index, retaining native snapshot and private-row visibility.
    pub fn probe_equal(
        &self,
        table: &str,
        field: &uqa_storage::ValueIndexKey,
        value: &Value,
    ) -> Result<Option<Vec<DocId>>> {
        if let Some(snapshot) = self.conn.native_snapshot()? {
            let Some(probe) = probe::IndexProbe::equal(value, &snapshot.control)? else {
                return Ok(None);
            };
            return native::probe(&snapshot, table, field, &probe);
        }
        // Unmanaged legacy writers cannot certify population maintenance. Their original hydration and sparse-repair path remains authoritative.
        Ok(None)
    }

    /// Seek the persisted values between two ends as Core orders them, with the same visibility and the same declined cases as an equality.
    pub fn probe_range(
        &self,
        table: &str,
        field: &uqa_storage::ValueIndexKey,
        low: std::ops::Bound<&Value>,
        high: std::ops::Bound<&Value>,
    ) -> Result<Option<Vec<DocId>>> {
        let Some(snapshot) = self.conn.native_snapshot()? else {
            return Ok(None);
        };
        let Some(probe) = probe::IndexProbe::range(low, high, &snapshot.control)? else {
            return Ok(None);
        };
        native::probe(&snapshot, table, field, &probe)
    }

    /// Visit ordered equality candidates without retaining their population. Unsupported snapshots or domains decline before invoking the callback.
    pub fn visit_equal(
        &self,
        table: &str,
        field: &uqa_storage::ValueIndexKey,
        value: &Value,
        visit: &mut dyn FnMut(DocId) -> bool,
    ) -> Result<bool> {
        let Some(snapshot) = self.conn.native_snapshot()? else {
            return Ok(false);
        };
        let Some(probe) = probe::IndexProbe::equal(value, &snapshot.control)? else {
            return Ok(false);
        };
        native::visit(&snapshot, table, field, &probe, visit)
    }

    pub fn fields(&self, table: &str) -> Result<Vec<uqa_storage::ValueIndexKey>> {
        if let Some(snapshot) = self.conn.native_snapshot()? {
            return native::fields(&snapshot, table);
        }
        self.conn.with(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT field FROM _btree_indexes
                 WHERE table_name = ?1
                 ORDER BY field",
            )?;
            let rows = stmt.query_map([table], |row| {
                row.get::<_, SQLiteValueIndexKey<uqa_storage::ValueIndexKey>>(0)
                    .map(|key| key.0)
            })?;
            let mut fields = Vec::new();
            for row in rows {
                fields.push(row?);
            }
            Ok(fields)
        })
    }

    pub fn repairs(&self) -> Result<Vec<(String, uqa_storage::ValueIndexKey)>> {
        if let Some(snapshot) = self.conn.native_snapshot()? {
            return native::repairs(&snapshot);
        }
        self.conn.with(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT table_name, field FROM _btree_index_repairs ORDER BY table_name, field",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, SQLiteValueIndexKey<uqa_storage::ValueIndexKey>>(1)?
                        .0,
                ))
            })?;
            let mut repairs = Vec::new();
            for row in rows {
                repairs.push(row?);
            }
            Ok(repairs)
        })
    }

    pub fn clear_repair(&self, table: &str, field: &uqa_storage::ValueIndexKey) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                native::clear_repair(snapshot, batch, table, field)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|conn| {
            conn.execute(
                "DELETE FROM _btree_index_repairs
                 WHERE table_name = ?1 AND field = ?2",
                params![table, SQLiteValueIndexKey(field)],
            )?;
            Ok(())
        })
    }

    /// Read one stored key without rebuilding or reevaluating its expression. Both metadata and entry come from the same retained native or connection read.
    pub fn read_entry(
        &self,
        table: &str,
        field: &uqa_storage::ValueIndexKey,
        doc_id: DocId,
    ) -> Result<uqa_storage::ValueIndexEntry> {
        if let Some(snapshot) = self.conn.native_snapshot()? {
            return native::read_entry(&snapshot, table, field, doc_id);
        }
        let id = encode_doc_id(doc_id)?;
        self.conn.with(|conn| {
            let encoded = conn
                .prepare_cached(
                    "SELECT entry.value_json FROM _btree_indexes AS definition
                     LEFT JOIN _btree_index_entries AS entry
                       ON entry.table_name = definition.table_name
                      AND entry.field = definition.field AND entry.doc_id = ?3
                     WHERE definition.table_name = ?1 AND definition.field = ?2",
                )?
                .query_row(params![table, SQLiteValueIndexKey(field), id], |row| {
                    row.get::<_, Option<String>>(0)
                })
                .optional()?;
            match encoded {
                None => Ok(uqa_storage::ValueIndexEntry::Unbuilt),
                Some(None) => Ok(uqa_storage::ValueIndexEntry::Absent),
                Some(Some(value)) => {
                    decode_value(&value).map(uqa_storage::ValueIndexEntry::Present)
                }
            }
        })
    }

    /// Load a complete persisted index. `None` means this field has not been
    /// built yet and the engine must backfill it from the document store once.
    pub fn load(
        &self,
        table: &str,
        field: &uqa_storage::ValueIndexKey,
    ) -> Result<Option<Vec<(DocId, Value)>>> {
        if let Some(snapshot) = self.conn.native_snapshot()? {
            return native::load(&snapshot, table, field);
        }
        self.conn.with(|conn| {
            let exists = conn
                .prepare_cached(
                    "SELECT 1 FROM _btree_indexes
                     WHERE table_name = ?1 AND field = ?2",
                )?
                .query_row(params![table, SQLiteValueIndexKey(field)], |row| {
                    row.get::<_, i64>(0)
                })
                .optional()?
                .is_some();
            if !exists {
                return Ok(None);
            }

            let mut stmt = conn.prepare_cached(
                "SELECT doc_id, value_json
                 FROM _btree_index_entries
                 WHERE table_name = ?1 AND field = ?2
                 ORDER BY doc_id",
            )?;
            let mut rows = stmt.query(params![table, SQLiteValueIndexKey(field)])?;
            let mut values = Vec::new();
            while let Some(row) = rows.next()? {
                let doc_id = decode_doc_id(row.get::<_, i64>(0)?)?;
                let encoded = row.get::<_, String>(1)?;
                values.push((doc_id, decode_value(&encoded)?));
            }
            Ok(Some(values))
        })
    }

    /// Atomically replace the complete persisted posting set and mark it built.
    pub fn replace(
        &self,
        table: &str,
        field: &uqa_storage::ValueIndexKey,
        values: &[(DocId, Value)],
    ) -> Result<()> {
        self.replace_many(table, &[(field, values)])
    }

    /// Apply a sparse structural repair while retaining every valid posting.
    /// All ids and values are encoded before opening the savepoint so a range
    /// or serialization error cannot leave half of the delta applied.
    pub fn repair(
        &self,
        table: &str,
        field: &uqa_storage::ValueIndexKey,
        stale_doc_ids: &[DocId],
        missing: &[(DocId, Value)],
    ) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                native::repair(snapshot, batch, table, field, stale_doc_ids, missing)
            })?
            .is_some()
        {
            return Ok(());
        }
        let stale_doc_ids = stale_doc_ids
            .iter()
            .map(|doc_id| encode_doc_id(*doc_id))
            .collect::<Result<Vec<_>>>()?;
        let missing = missing
            .iter()
            .map(|(doc_id, value)| Ok((encode_doc_id(*doc_id)?, encode_value(value)?)))
            .collect::<Result<Vec<_>>>()?;
        self.conn.with_mut(|conn| {
            let tx = conn.savepoint()?;
            tx.execute(
                "INSERT OR IGNORE INTO _btree_indexes (table_name, field)
                 VALUES (?1, ?2)",
                params![table, SQLiteValueIndexKey(field)],
            )?;
            {
                let mut delete = tx.prepare_cached(
                    "DELETE FROM _btree_index_entries
                     WHERE table_name = ?1 AND field = ?2 AND doc_id = ?3",
                )?;
                for doc_id in &stale_doc_ids {
                    delete.execute(params![table, SQLiteValueIndexKey(field), doc_id])?;
                }
            }
            {
                let mut insert = tx.prepare_cached(
                    "INSERT INTO _btree_index_entries
                       (table_name, field, doc_id, value_json)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (table_name, field, doc_id)
                     DO UPDATE SET value_json = excluded.value_json",
                )?;
                for (doc_id, value_json) in &missing {
                    insert.execute(params![
                        table,
                        SQLiteValueIndexKey(field),
                        doc_id,
                        value_json
                    ])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Atomically replace several complete posting sets for one table. Repair
    /// paths commonly rebuild every indexed column together; one savepoint and
    /// one set of prepared statements avoids repeating `SQLite` setup per field.
    pub fn replace_many(
        &self,
        table: &str,
        indexes: &[(&uqa_storage::ValueIndexKey, &[(DocId, Value)])],
    ) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                native::replace_many(snapshot, batch, table, indexes)
            })?
            .is_some()
        {
            return Ok(());
        }
        let encoded = indexes
            .iter()
            .map(|(field, values)| {
                let values = values
                    .iter()
                    .map(|(doc_id, value)| Ok((encode_doc_id(*doc_id)?, encode_value(value)?)))
                    .collect::<Result<Vec<_>>>()?;
                Ok((*field, values))
            })
            .collect::<Result<Vec<_>>>()?;
        self.conn.with_mut(|conn| {
            let tx = conn.savepoint()?;
            {
                let mut delete = tx.prepare_cached(
                    "DELETE FROM _btree_index_entries
                     WHERE table_name = ?1 AND field = ?2",
                )?;
                let mut mark = tx.prepare_cached(
                    "INSERT OR IGNORE INTO _btree_indexes (table_name, field)
                     VALUES (?1, ?2)",
                )?;
                let mut insert = tx.prepare_cached(
                    "INSERT INTO _btree_index_entries
                       (table_name, field, doc_id, value_json)
                     VALUES (?1, ?2, ?3, ?4)",
                )?;
                for (field, values) in &encoded {
                    delete.execute(params![table, SQLiteValueIndexKey(*field)])?;
                    mark.execute(params![table, SQLiteValueIndexKey(*field)])?;
                    for (doc_id, value_json) in values {
                        insert.execute(params![
                            table,
                            SQLiteValueIndexKey(*field),
                            doc_id,
                            value_json
                        ])?;
                    }
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Write the entries of a document whose identity no document of the table ever had in `namespace`, so that no entry of that identity exists to replace. The legacy tables replace by primary key either way.
    pub fn apply_unused_write(
        &self,
        table: &str,
        doc_id: DocId,
        values: &BTreeMap<uqa_storage::ValueIndexKey, Value>,
        namespace: uqa_storage::document_store::identifiers::DocumentIdNamespace,
    ) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                native::apply_write(
                    snapshot,
                    batch,
                    table,
                    doc_id,
                    Some(values),
                    Some(namespace),
                )
            })?
            .is_some()
        {
            return Ok(());
        }
        self.apply_write(table, doc_id, Some(values))
    }

    /// Apply one document write to every persisted field currently loaded by
    /// the engine. A replacement uses the `(table, field, doc_id)` primary key,
    /// so updates never need a separate old-value delete.
    pub fn apply_write(
        &self,
        table: &str,
        doc_id: DocId,
        values: Option<&BTreeMap<uqa_storage::ValueIndexKey, Value>>,
    ) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                native::apply_write(snapshot, batch, table, doc_id, values, None)
            })?
            .is_some()
        {
            return Ok(());
        }
        let doc_id = encode_doc_id(doc_id)?;
        let encoded = values
            .map(|values| {
                values
                    .iter()
                    .map(|(field, value)| Ok((field.clone(), encode_value(value)?)))
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?;
        self.conn.with_mut(|conn| {
            let tx = conn.savepoint()?;
            match encoded.as_ref() {
                Some(values) => {
                    let mut stmt = tx.prepare_cached(
                        "INSERT INTO _btree_index_entries
                           (table_name, field, doc_id, value_json)
                         SELECT ?1, ?2, ?3, ?4
                         WHERE EXISTS (
                             SELECT 1 FROM _btree_indexes
                             WHERE table_name = ?1 AND field = ?2
                         )
                         ON CONFLICT (table_name, field, doc_id)
                         DO UPDATE SET value_json = excluded.value_json",
                    )?;
                    for (field, value_json) in values {
                        stmt.execute(params![
                            table,
                            SQLiteValueIndexKey(field),
                            doc_id,
                            value_json
                        ])?;
                    }
                }
                None => {
                    tx.execute(
                        "DELETE FROM _btree_index_entries
                         WHERE table_name = ?1 AND doc_id = ?2",
                        params![table, doc_id],
                    )?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn drop_index(&self, table: &str, field: &uqa_storage::ValueIndexKey) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| native::drop_index(snapshot, batch, table, field))?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with_mut(|conn| {
            let tx = conn.savepoint()?;
            tx.execute(
                "DELETE FROM _btree_index_entries
                 WHERE table_name = ?1 AND field = ?2",
                params![table, SQLiteValueIndexKey(field)],
            )?;
            tx.execute(
                "DELETE FROM _btree_indexes
                 WHERE table_name = ?1 AND field = ?2",
                params![table, SQLiteValueIndexKey(field)],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// TRUNCATE keeps the index definitions but removes every posting.
    pub fn clear_table(&self, table: &str) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| native::clear_table(snapshot, batch, table))?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|conn| {
            conn.execute(
                "DELETE FROM _btree_index_entries WHERE table_name = ?1",
                params![table],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Catalog;

    fn store() -> SQLiteBTreeIndexStore {
        let conn = ManagedConnection::open_in_memory().unwrap();
        let _catalog = Catalog::open(conn.clone()).unwrap();
        conn.with(|connection| {
            connection.execute_batch(
                "INSERT INTO _documents (table_name, doc_id, body)
                 VALUES ('messages', 1, '{}'), ('messages', 2, '{}');",
            )?;
            Ok(())
        })
        .unwrap();
        SQLiteBTreeIndexStore::new(conn)
    }

    #[test]
    fn stored_point_reads_preserve_null_absence_and_selected_namespace() {
        use uqa_storage::{ValueIndexEntry, ValueIndexKey};
        let store = store();
        let column = ValueIndexKey::Column("price".into());
        let named = ValueIndexKey::Index("price".into());
        assert_eq!(
            store.read_entry("messages", &column, 1).unwrap(),
            ValueIndexEntry::Unbuilt
        );
        store
            .replace("messages", &column, &[(1, Value::Null)])
            .unwrap();
        store
            .replace(
                "messages",
                &named,
                &[(1, Value::Row(vec![Value::Int(5)].into()))],
            )
            .unwrap();
        assert_eq!(
            store.read_entry("messages", &column, 1).unwrap(),
            ValueIndexEntry::Present(Value::Null)
        );
        assert_eq!(
            store.read_entry("messages", &column, 2).unwrap(),
            ValueIndexEntry::Absent
        );
        assert_eq!(
            store.read_entry("messages", &named, 1).unwrap(),
            ValueIndexEntry::Present(Value::Row(vec![Value::Int(5)].into()))
        );
        store.clear_table("messages").unwrap();
        assert_eq!(
            store.read_entry("messages", &column, 1).unwrap(),
            ValueIndexEntry::Absent
        );
        store.drop_index("messages", &column).unwrap();
        assert_eq!(
            store.read_entry("messages", &column, 1).unwrap(),
            ValueIndexEntry::Unbuilt
        );
    }

    #[test]
    fn tagged_values_round_trip_without_untagged_serde_ambiguity() {
        let values = vec![
            Value::Null,
            Value::Bool(true),
            Value::Int(7),
            Value::Float(-0.0),
            Value::Float(f64::NAN),
            Value::Str("seven".into()),
            Value::FixedChar("seven   ".into()),
            Value::Bytes(vec![1, 2, 3]),
            Value::Json("{\"b\":2,\"a\":1}".into()),
            Value::JsonB("{\"a\": 1, \"b\": 2}".into()),
            Value::List(vec![Value::Int(1), Value::Int(2)]),
            Value::LegacyVector(
                LegacyVectorValue::try_new(uqa_core::LegacyVectorKind::SmallInteger, vec![])
                    .unwrap(),
            ),
            Value::LegacyVector(
                LegacyVectorValue::try_new(
                    uqa_core::LegacyVectorKind::Oid,
                    vec![Value::Int(0), Value::Int(4_294_967_295)],
                )
                .unwrap(),
            ),
            Value::Map(BTreeMap::from([("k".into(), Value::Str("v".into()))])),
            Value::Record(uqa_core::RecordValue::from_parts(
                vec![("n".into(), Value::Float(0.1))],
                Some(20_001),
            )),
        ];
        for value in values {
            let decoded = decode_value(&encode_value(&value).unwrap()).unwrap();
            match (&value, &decoded) {
                (Value::Float(left), Value::Float(right)) if left.is_nan() => {
                    assert!(right.is_nan());
                }
                _ => assert!(decoded.has_same_representation(&value)),
            }
        }
    }

    #[test]
    fn replace_load_write_delete_and_clear_round_trip() {
        let store = store();
        store
            .replace(
                "messages",
                &"public_id".into(),
                &[(1, Value::Str("m1".into())), (2, Value::Null)],
            )
            .unwrap();
        assert_eq!(
            store.load("messages", &"public_id".into()).unwrap(),
            Some(vec![(1, Value::Str("m1".into())), (2, Value::Null)])
        );
        assert_eq!(
            store.fields("messages").unwrap(),
            vec![uqa_storage::ValueIndexKey::from("public_id")]
        );

        store
            .apply_write(
                "messages",
                2,
                Some(&BTreeMap::from([
                    ("public_id".into(), Value::Str("m2".into())),
                    ("not_built".into(), Value::Int(9)),
                ])),
            )
            .unwrap();
        store.apply_write("messages", 1, None).unwrap();
        assert_eq!(
            store.load("messages", &"public_id".into()).unwrap(),
            Some(vec![(2, Value::Str("m2".into()))])
        );

        store.clear_table("messages").unwrap();
        assert_eq!(
            store.load("messages", &"public_id".into()).unwrap(),
            Some(vec![])
        );
        store.drop_index("messages", &"public_id".into()).unwrap();
        assert_eq!(store.load("messages", &"public_id".into()).unwrap(), None);
    }

    #[test]
    fn sparse_repair_preserves_valid_postings() {
        let store = store();
        store
            .replace(
                "messages",
                &"public_id".into(),
                &[(1, Value::Str("m1".into())), (2, Value::Str("m2".into()))],
            )
            .unwrap();
        let row_id_before: i64 = store
            .conn
            .with(|conn| {
                Ok(conn.query_row(
                    "SELECT rowid FROM _btree_index_entries
                     WHERE table_name = 'messages'
                       AND field = 'public_id' AND doc_id = 2",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        store
            .conn
            .with(|conn| {
                conn.execute(
                    "INSERT INTO _documents (table_name, doc_id, body)
                     VALUES ('messages', 3, '{}')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        store
            .repair(
                "messages",
                &"public_id".into(),
                &[1],
                &[(3, Value::Str("m3".into()))],
            )
            .unwrap();

        assert_eq!(
            store.load("messages", &"public_id".into()).unwrap(),
            Some(vec![
                (2, Value::Str("m2".into())),
                (3, Value::Str("m3".into()))
            ])
        );
        let row_id_after: i64 = store
            .conn
            .with(|conn| {
                Ok(conn.query_row(
                    "SELECT rowid FROM _btree_index_entries
                     WHERE table_name = 'messages'
                       AND field = 'public_id' AND doc_id = 2",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(row_id_after, row_id_before);
    }

    #[test]
    fn out_of_range_document_ids_fail_before_replacing_existing_entries() {
        let store = store();
        store
            .replace(
                "messages",
                &"public_id".into(),
                &[(1, Value::Str("m1".into()))],
            )
            .unwrap();

        let error = store
            .replace(
                "messages",
                &"public_id".into(),
                &[(u64::MAX, Value::Str("overflow".into()))],
            )
            .unwrap_err();
        assert!(error.to_string().contains("does not fit in SQLite INTEGER"));
        assert_eq!(
            store.load("messages", &"public_id".into()).unwrap(),
            Some(vec![(1, Value::Str("m1".into()))])
        );

        let error = store
            .apply_write(
                "messages",
                u64::MAX,
                Some(&BTreeMap::from([(
                    "public_id".into(),
                    Value::Str("overflow".into()),
                )])),
            )
            .unwrap_err();
        assert!(error.to_string().contains("does not fit in SQLite INTEGER"));
    }

    #[test]
    fn negative_persisted_document_id_is_reported_as_corruption() {
        let store = store();
        store
            .replace(
                "messages",
                &"public_id".into(),
                &[(1, Value::Str("m1".into()))],
            )
            .unwrap();
        store
            .conn
            .with(|conn| {
                conn.execute(
                    "INSERT INTO _documents (table_name, doc_id, body)
                     VALUES ('messages', -1, '{}')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO _btree_index_entries
                       (table_name, field, doc_id, value_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        "messages",
                        "public_id",
                        -1_i64,
                        encode_value(&Value::Str("corrupt".into()))?
                    ],
                )?;
                Ok(())
            })
            .unwrap();

        let error = store.load("messages", &"public_id".into()).unwrap_err();
        assert!(error
            .to_string()
            .contains("invalid negative document id -1"));
    }
}
