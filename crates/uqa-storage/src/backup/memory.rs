//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native memory image properties remain independent of SQL reconstruction.

mod address;
mod header;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod import;
mod table;
pub use address::{
    memory_image_namespace, read_memory_image_address, DecodedMemoryImageAddress,
    DecodedMemoryTableUnit, MemoryImageFamily, MemoryImageKey, MemoryImageName, MemoryTableUnit,
};
pub use header::MemoryImageHeader;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use import::{MemoryImageImportReader, MemoryImageImportUnit};
pub use table::{
    memory_table_metadata_input, memory_table_metadata_reader, read_memory_table_metadata,
    read_memory_table_metadata_from, DecodedMemoryTableMetadata, MemoryRelationIdentities,
    MemoryTableMetadata, MemoryTableProperties, MemoryTableStatistics,
};

/// Catalog component slots emitted by the current engine.
pub const MEMORY_IMAGE_CATALOG_COUNT: u16 = 32;
/// High bit of a catalog slot marking an optional/advisory component that older readers may skip.
pub const OPTIONAL_CATALOG_SLOT_BIT: u16 = 0x8000;
/// Critical companion for configured table policies and enable/force flags.
pub const MEMORY_IMAGE_ROW_SECURITY_SLOT: u8 = 10;
/// Table metadata component slots emitted by the current engine (`0` is always core table properties).
pub const MEMORY_IMAGE_TABLE_METADATA_COUNT: u8 = MEMORY_IMAGE_ROW_SECURITY_SLOT + 1;
/// High bit of a table metadata slot marking an optional/advisory component that older readers may skip.
pub const OPTIONAL_TABLE_METADATA_SLOT_BIT: u8 = 0x80;
/// Named graph, model, path-index and analyzer resource families.
pub const MEMORY_IMAGE_RESOURCE_KINDS: u8 = 4;
