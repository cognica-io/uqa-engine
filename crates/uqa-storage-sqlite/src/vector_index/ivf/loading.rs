//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! IVF catalog metadata and candidate-list loading.

use rusqlite::{params, OptionalExtension};
use uqa_core::DocId;

use super::metadata::{usize_to_i64, SQLiteIVFMeta};
use super::SQLiteIVFIndex;
use crate::vector_index::codec::{blob_to_vector, decode_doc_id};
use crate::Result as SQLiteResult;

impl SQLiteIVFIndex {
    pub(super) fn load_meta(&self) -> SQLiteResult<Option<SQLiteIVFMeta>> {
        if let Some(meta) = self.persistent.read_native(super::native::load_metadata)? {
            return Ok(meta);
        }
        let row = self.persistent.conn.with(|conn| {
            Ok(conn
                .query_row(
                    "SELECT dimensions, nlist, nprobe, train_threshold, state,
                        trained_size, deletes_since_train, vector_count
                   FROM _ivf_indexes
                  WHERE table_name = ?1 AND field = ?2",
                    params![
                        self.persistent.table.as_str(),
                        self.persistent.field.as_str()
                    ],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, i64>(5)?,
                            row.get::<_, i64>(6)?,
                            row.get::<_, i64>(7)?,
                        ))
                    },
                )
                .optional()?)
        })?;
        row.map(super::metadata::decode_metadata).transpose()
    }

    pub(super) fn load_centroids(&self) -> SQLiteResult<Vec<Vec<f32>>> {
        self.persistent.conn.with(|conn| {
            let mut centroids = Vec::new();
            self.visit_centroids(conn, |_, row| {
                let (_, bytes) = uqa_storage::ivf_index::IVFCellMoments::decode(row)?;
                let centroid = blob_to_vector(bytes)?;
                self.persistent.validate_dimensions_sqlite(&centroid)?;
                centroids.push(centroid);
                Ok(())
            })?;
            Ok(centroids)
        })
    }

    pub(super) fn visit_centroids(
        &self,
        conn: &rusqlite::Connection,
        mut visit: impl FnMut(usize, &[u8]) -> SQLiteResult<()>,
    ) -> SQLiteResult<()> {
        let mut statement=conn.prepare("SELECT centroid_id,vector FROM _ivf_centroids WHERE table_name=?1 AND field=?2 ORDER BY centroid_id")?;
        let mut rows = statement.query(params![
            self.persistent.table.as_str(),
            self.persistent.field.as_str()
        ])?;
        while let Some(row) = rows.next()? {
            let id = super::super::codec::i64_to_usize("centroid_id", row.get(0)?)?;
            let bytes = super::super::native::blob(row.get_ref(1)?)?;
            visit(id, bytes)?;
        }
        Ok(())
    }

    pub(super) fn load_candidates(
        &self,
        centroids: &[usize],
    ) -> SQLiteResult<Vec<(DocId, Vec<f32>)>> {
        self.persistent.conn.with(|conn| {
            let mut output = Vec::new();
            let mut statement = conn.prepare(
                "SELECT v.doc_id, v.vector
                   FROM _ivf_assignments a
                   JOIN _vectors v
                     ON v.table_name = a.table_name AND v.field = a.field
                    AND v.doc_id = a.doc_id AND v.vector_ordinal = a.vector_ordinal
                  WHERE a.table_name = ?1 AND a.field = ?2 AND a.centroid_id = ?3
                  ORDER BY v.doc_id, v.vector_ordinal",
            )?;
            for centroid in centroids {
                let rows = statement.query_map(
                    params![
                        self.persistent.table.as_str(),
                        self.persistent.field.as_str(),
                        usize_to_i64("centroid_id", *centroid)?
                    ],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
                )?;
                for row in rows {
                    let (doc_id, blob) = row?;
                    let vector = blob_to_vector(&blob)?;
                    self.persistent.validate_dimensions_sqlite(&vector)?;
                    output.push((decode_doc_id(doc_id)?, vector));
                }
            }
            Ok(output)
        })
    }
}
