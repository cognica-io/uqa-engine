//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read field and cell records on one committed or private snapshot.
//! Neither the assignment stream nor the canonical payloads enter this query.

use super::SQLiteIVFIndex;
use crate::{
    mvcc::native::NativeRecordFamily as Family,
    vector_index::native::{blob, integer},
    SQLiteError,
};
use uqa_storage::{
    ivf_index::IVFDirectionalEstimate,
    read_control::StorageReadControl,
    vector_index::{SharedUnitSum, VectorBackgroundMoments, VectorSecondMoment},
    StorageBackendResult,
};

impl SQLiteIVFIndex {
    pub(super) fn read_background(
        &self,
        query: &[f32],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<VectorBackgroundMoments>> {
        let calculate =
            |sum: &SharedUnitSum,
             visit: &mut dyn FnMut(&mut IVFDirectionalEstimate<'_>) -> crate::Result<()>|
             -> crate::Result<_> {
                let Some(moments) = sum.moments(self.persistent.dimensions, query, control)? else {
                    return Ok(None);
                };
                if moments.second_moment != VectorSecondMoment::Unavailable {
                    return Ok(Some(moments));
                }
                let mut estimate = IVFDirectionalEstimate::new(query);
                visit(&mut estimate)?;
                Ok(Some(estimate.finish(moments)?))
            };
        if let Some(moments) = self.persistent.read_native(|read| {
            let sum = read.snapshot.vector_sum(
                read.owner,
                self.persistent.field.as_bytes(),
                self.persistent.dimensions,
                control,
            )?;
            calculate(&sum, &mut |estimate| {
                if let Some(owner) = read.owner {
                    read.snapshot.visit_rows(
                        Family::IVFCentroids,
                        Some(owner),
                        &[read.field()],
                        |row| {
                            let id = usize::try_from(integer(row[2])?).map_err(|_| {
                                SQLiteError::StorageBackend(
                                    "invalid native IVF centroid sequence".into(),
                                )
                            })?;
                            estimate.observe_record(id, blob(row[3])?, control)?;
                            Ok(())
                        },
                    )?;
                }
                Ok(())
            })
        })? {
            return Ok(moments);
        }
        let (moments, _) = self.persistent.conn.with_snapshot(|conn, identity| {
            let sum = self.persistent.physical_sum(conn, identity, control)?;
            calculate(&sum, &mut |estimate| {
                self.visit_centroids(conn, |id, bytes| {
                    estimate.observe_record(id, bytes, control)?;
                    Ok(())
                })
            })
        })?;
        Ok(moments)
    }
}
