//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Committed Engine generations adapt retained native owners to the shared image stream.

pub(super) mod restore;

mod catalogs;
mod data;
mod entries;
mod field_analyzers;
mod large_objects;
mod readers;
mod resources;
mod table_cursor;
mod tables;

use crate::Engine;
use uqa_storage::{
    backup::{
        BackupCut, BackupResult, ImageFormat, MemoryImageHeader, NativeBackupImage,
        OwnedBackupImage, SnapshotId,
    },
    read_control::StorageReadControl,
};

#[cfg(test)]
pub(super) fn capture(
    engine: &Engine,
    control: &StorageReadControl,
) -> BackupResult<OwnedBackupImage> {
    from_snapshot(engine, engine.capture_committed_memory(control)?, control)
}

pub(super) fn from_snapshot(
    engine: &Engine,
    source: crate::state::SnapshotCut,
    control: &StorageReadControl,
) -> BackupResult<OwnedBackupImage> {
    OwnedBackupImage::capture(control, || {
        let database = engine.storage.memory_database_id()?;
        let header = MemoryImageHeader {
            source: database,
            catalog_oid_position: *source.catalog_oids.get()?,
            namespace_tuple_end: *source.namespace_tuple_end.get()?,
            relation_tuple_ends: *source.relation_tuple_ends.get()?,
        };
        let cut = BackupCut {
            source: database,
            snapshot: SnapshotId::new()?,
            format: ImageFormat::MEMORY,
            sequence: None,
        };
        NativeBackupImage::new(cut, entries::Entries::new(source, header), control)
    })
}

#[cfg(test)]
mod tests;
