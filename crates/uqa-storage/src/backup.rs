//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Provider-independent backup image and immutable repository formats.
//!
//! Native local repositories provide immutable packs, verified publication and
//! prepared-image recovery. Source snapshots and restored database activation
//! remain provider-owned operations. Decoding a root alone does not prove that
//! its objects exist, authenticate, or form a complete provider image.

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod destination;
mod error;
mod frame;
mod functions;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod import;
mod inventory;
mod mapping;
mod memory;
mod records;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod repository;
mod root;
mod source;
mod types;
mod view_queries;
pub use view_queries::{BackupCatalogField, BackupCatalogTextInput, BackupTableField};

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use memory::{MemoryImageImportReader, MemoryImageImportUnit};

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use repository::{
    BackupCaptureObserver, BackupCapturePhase, BackupCaptureProgress, BackupCaptureReport,
    BackupCaptureStep, BackupCollectionReport, BackupCopyReport, BackupFunctionReader,
    BackupImageCapture, BackupImageReader, BackupImageStatistics, BackupLease, BackupLeaseInput,
    BackupListing, BackupOperation, BackupPack, BackupReadStep, BackupRestoreFactory,
    BackupRestoreImporter, BackupRestoreJob, BackupRestoreOperation, BackupRestoreStep,
    BackupRestoreWork, BackupRestoreWorkStep, LocalRepository, PackObject, PackRange,
    PreparedRestoreStep, PreparedRestoreValidation, RestoreDirectory, RestoreFileWork,
    RestoredDatabase, VerifiedBackupImage,
};

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use destination::{
    restored_database_path, BackupFileInput, BackupImageImportStep, BackupImageValidationStep,
    BackupImageValidationWork, BackupImageValidator, BackupImportLimits,
    OwnedBackupImageValidation, OwnedPersistentBackupImport, PersistentBackupImport,
    PersistentBackupTarget,
};
pub use error::{BackupError, BackupResult};
pub use frame::{read_frame, write_frame, BackupKey, FrameContext, FrameKind, Protection};
pub use functions::{
    BackupFunctionDigestJob, BackupFunctionKind, BackupFunctionReference, BackupFunctionSource,
};
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use import::{
    BackupRecordImageWriter, BackupRecordImportMapping, MappedRecordImageImportReader,
    RecordImageImportProgress, RecordImageImportUnit,
};
pub use inventory::{InventoryEntry, InventoryReader, InventorySummary, InventoryWriter};
pub use mapping::{BackupRecordMapping, MappedRecordBackupImage};
pub use memory::{
    memory_image_namespace, memory_table_metadata_input, memory_table_metadata_reader,
    read_memory_image_address, read_memory_table_metadata, read_memory_table_metadata_from,
    DecodedMemoryImageAddress, DecodedMemoryTableMetadata, DecodedMemoryTableUnit,
    MemoryCatalogSlot, MemoryImageFamily, MemoryImageHeader, MemoryImageKey, MemoryImageName,
    MemoryRelationIdentities, MemoryTableMetadata, MemoryTableProperties, MemoryTableStatistics,
    MemoryTableUnit, MEMORY_IMAGE_CATALOG_COUNT, MEMORY_IMAGE_RESOURCE_KINDS,
    MEMORY_IMAGE_ROW_SECURITY_SLOT, MEMORY_IMAGE_TABLE_METADATA_COUNT, OPTIONAL_CATALOG_SLOT_BIT,
    OPTIONAL_TABLE_METADATA_SLOT_BIT,
};
pub use records::{
    RecordImageCursor, RecordImageFamily, RecordImageHasher, RecordImageStep, RecordImageUnit,
};
pub use root::BackupRoot;
pub use source::{
    BackupImageSource, BackupSourceStatistics, BackupSourceStep, BackupSourceUnit,
    NativeBackupImage, NativeImageEntries, NativeImageStep, NativeImageUnit, OwnedBackupImage,
    SourceUnitHash, UnitFingerprint,
};
pub use types::{
    BackupCapabilities, BackupCut, BackupId, BackupLimits, ImageDigest, ImageFormat, ImageProvider,
    NamespaceId, ObjectId, ObjectSpan, ParseBackupIdentityError, ProtectionId, RepositoryId,
    RestoreId, SnapshotId, UnitAddress, UnitKind,
};

#[cfg(test)]
mod tests;
