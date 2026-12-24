//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native image membership preserves evaluated rows and the stable data namespace.

use rusqlite::types::ValueRef;
use uqa_core::memory::BudgetedVec;
use uqa_storage::{
    backup::{
        BackupCatalogField, BackupCatalogTextInput, BackupCut, BackupError, BackupImageSource,
        BackupRecordMapping, BackupResult, BackupSourceStatistics, BackupSourceStep,
        BackupSourceUnit, ImageFormat, ImageProvider, MappedRecordBackupImage, NamespaceId,
        RecordImageCursor,
    },
    catalog::input::CatalogInputLimits,
    key_value::diskann_backup_membership,
    mvcc::{CommittedRecordSnapshot, DatabaseId, NotificationRecordLayout, VersionError},
    read_control::StorageReadControl,
};

use super::{
    decode_record, NativeRecordFamily, NativeRecordIdentity, NativeRecordNamespace,
    NativeRecordOwner,
};
use crate::ManagedConnection;

const NAMESPACE: [u8; 16] = *b"UQA-NATIVE-IMG01";
const HEADER_BYTES: usize = 56;

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod import;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use import::SQLiteNativeImageImportReader;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod restore;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use restore::SQLiteNativeBackupImport;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(super) mod validation;

#[cfg(all(test, any(windows, all(unix, not(target_os = "emscripten")))))]
mod test_image;
#[cfg(all(test, any(windows, all(unix, not(target_os = "emscripten")))))]
mod tests;

struct Mapping {
    header: [u8; HEADER_BYTES],
    namespace: DatabaseId,
    notification: BudgetedVec<u8>,
    // A mapping belongs to one immutable backup cut. Consecutive documents
    // and index entries of a generation share its membership decision.
    last_heap: parking_lot::Mutex<Option<(NativeRecordOwner, bool)>>,
}

impl Mapping {
    fn heap_visible(
        &self,
        records: &dyn CommittedRecordSnapshot,
        owner: NativeRecordOwner,
        control: &StorageReadControl,
    ) -> BackupResult<bool> {
        let last = *self.last_heap.lock();
        if let Some((_, visible)) = last.filter(|(previous, _)| *previous == owner) {
            return Ok(visible);
        }
        let marker = NativeRecordIdentity::new(NativeRecordFamily::RetiredHeaps, owner)?
            .encode_key(&[], control)?;
        let visible = !records
            .metadata(&marker, control)?
            .is_some_and(|record| record.live);
        *self.last_heap.lock() = Some((owner, visible));
        Ok(visible)
    }
}

impl BackupRecordMapping for Mapping {
    fn format(&self) -> ImageFormat {
        ImageFormat::new(ImageProvider::SQLiteNative, 1).expect("fixed nonzero image version")
    }
    fn namespace(&self) -> NamespaceId {
        NamespaceId::from_bytes(NAMESPACE).expect("fixed nonzero namespace")
    }
    fn header(&self) -> &[u8] {
        &self.header
    }

    fn stored_catalog_text(
        &self,
        records: &RecordImageCursor,
        field: BackupCatalogField<'_>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> BackupResult<Option<BackupCatalogTextInput>> {
        use uqa_storage::backup::BackupTableField;
        let owner = NativeRecordOwner::Database(self.namespace);
        match field {
            BackupCatalogField::ViewQuery => {
                let prefix = NativeRecordIdentity::new(NativeRecordFamily::Views, owner)?
                    .encode_prefix(&[], control)?;
                BackupCatalogTextInput::from_text_records(
                    records,
                    &prefix,
                    super::row::view_definition_range,
                    limits,
                    control,
                )
            }
            BackupCatalogField::MetadataPrefix(prefix) => {
                control.check_value_size(prefix.len(), limits.maximum_key_bytes)?;
                let key = NativeRecordIdentity::new(NativeRecordFamily::Metadata, owner)?
                    .encode_text_prefix(prefix.as_bytes(), control)?;
                BackupCatalogTextInput::from_metadata_records(
                    records,
                    &key,
                    super::row::metadata_value_range,
                    limits,
                    control,
                )
            }
            BackupCatalogField::Table(field) => {
                let locate = match field {
                    BackupTableField::Columns => super::row::table_columns_range,
                    BackupTableField::Constraints => super::row::table_constraints_range,
                };
                let prefix =
                    NativeRecordIdentity::family_prefix(NativeRecordFamily::Tables, control)?;
                BackupCatalogTextInput::from_metadata_records(
                    records, &prefix, locate, limits, control,
                )
            }
            BackupCatalogField::Metadata(name) => {
                control.check_value_size(name.len(), limits.maximum_key_bytes)?;
                let key = NativeRecordIdentity::new(NativeRecordFamily::Metadata, owner)?
                    .encode_key(&[ValueRef::Text(name.as_bytes())], control)?;
                BackupCatalogTextInput::from_metadata_key(
                    records,
                    &key,
                    Some(super::row::metadata_value_range),
                    limits,
                    control,
                )
            }
        }
        .map(Some)
    }
    fn include(
        &self,
        records: &dyn CommittedRecordSnapshot,
        key: &[u8],
        control: &StorageReadControl,
    ) -> BackupResult<(bool, usize)> {
        let identity = NativeRecordIdentity::decode_full(key, control)?;
        if let NativeRecordOwner::Database(namespace) = identity.owner() {
            if namespace != self.namespace {
                return Err(BackupError::Invalid(
                    "native image record namespace mismatch",
                ));
            }
        }
        if key == &*self.notification {
            return Ok((false, 0));
        }
        // A retained snapshot before TRUNCATE still needs the old records. A
        // later image contains only the replacement's data, under logical names.
        if identity.family() == NativeRecordFamily::RetiredHeaps {
            return Ok((false, 0));
        }
        let mut heap = identity.family().heap_record().then_some(identity.owner());
        if identity.family() == NativeRecordFamily::Metadata {
            NativeRecordIdentity::visit_key_components(key, control, |_, value| {
                if let ValueRef::Text(name) = value {
                    heap =
                        uqa_storage::mvcc::HeapRetirementKeys::table_for_key(name).map(|table| {
                            NativeRecordOwner::Object {
                                identity: table.object,
                                generation: table.generation,
                            }
                        });
                }
                Ok(())
            })?;
        }
        if let Some(owner) = heap {
            return Ok((self.heap_visible(records, owner, control)?, 0));
        }
        if identity.family() != NativeRecordFamily::DiskANNRecords {
            return Ok((true, 0));
        }
        let mut logical = BudgetedVec::new(control.memory());
        NativeRecordIdentity::visit_key_components(key, control, |_, value| {
            let ValueRef::Blob(bytes) = value else {
                return Err(VersionError::InvalidEncoding(
                    "native image DiskANN key is not binary",
                ));
            };
            logical.extend_from_slice(bytes)?;
            Ok(())
        })?;
        Ok(diskann_backup_membership(&logical, |state_key, output| {
            let key = identity
                .encode_key(&[ValueRef::Blob(state_key)], control)
                .map_err(VersionError::into_storage_error)?;
            let length = super::binary_pair_limit(state_key.len(), output.len())
                .map_err(VersionError::into_storage_error)?;
            let mut row = BudgetedVec::new(control.memory());
            row.reserve(length)?;
            for _ in 0..length {
                row.push(0)?;
            }
            let chunk = records
                .read_value_chunk(&key, 0, &mut row, control)
                .map_err(VersionError::into_storage_error)?
                .ok_or_else(|| {
                    VersionError::InvalidEncoding("native backup generation has no state")
                        .into_storage_error()
                })?;
            if chunk.total_bytes() != Some(length) || chunk.copied() != length {
                return Err(
                    VersionError::InvalidEncoding("native backup generation state length")
                        .into_storage_error(),
                );
            }
            let (_, values) =
                decode_record(&key, &row, control).map_err(VersionError::into_storage_error)?;
            let [ValueRef::Blob(logical), ValueRef::Blob(state)] = &*values else {
                return Err(
                    VersionError::InvalidEncoding("native backup generation state row")
                        .into_storage_error(),
                );
            };
            if *logical != state_key || state.len() != output.len() {
                return Err(VersionError::InvalidEncoding(
                    "native backup generation state binding",
                )
                .into_storage_error());
            }
            output.copy_from_slice(state);
            Ok(length)
        })?)
    }
}

/// A complete native record-image stream over one committed record/allocator cut. The header preserves the data namespace and native mapping version separately from transaction history. Native rows retain their exact revisions and evaluated bytes; notification delivery and unpublished/retired `DiskANN` payloads are excluded. Import and logical dependency validation are separate owners.
pub struct SQLiteNativeBackupImage(MappedRecordBackupImage<Mapping>);

impl SQLiteNativeBackupImage {
    pub(crate) fn capture(
        connection: &ManagedConnection,
        control: &StorageReadControl,
    ) -> BackupResult<Self> {
        let (namespace, snapshot) = connection.capture_native_backup_snapshot(control)?;
        let mut header = [0; HEADER_BYTES];
        header[..8].copy_from_slice(b"UQANVI01");
        header[8..24].copy_from_slice(&snapshot.database_id().as_bytes());
        header[24..32].copy_from_slice(&snapshot.records().sequence().as_u64().to_be_bytes());
        header[32..48].copy_from_slice(&namespace.as_bytes());
        header[48..52].copy_from_slice(&super::format::CURRENT_VERSION.to_be_bytes());
        let last_family = super::format::image_family_ceiling(super::format::CURRENT_VERSION)
            .expect("current native record image has assigned families");
        header[52..54].copy_from_slice(&last_family.id().to_be_bytes());
        header[54..].copy_from_slice(&super::format::NATIVE_CATALOG_VERSION.to_be_bytes());
        let mapping = Mapping {
            last_heap: parking_lot::Mutex::default(),
            header,
            namespace,
            notification: NativeRecordNamespace(namespace).key(control)?,
        };
        Ok(Self(MappedRecordBackupImage::from_mapping(
            snapshot, mapping, control,
        )?))
    }

    pub const fn cut(&self) -> BackupCut {
        self.0.cut()
    }
    pub fn advance(&mut self, positions: usize) -> BackupResult<BackupSourceStep> {
        self.0.advance(positions)
    }
    pub fn current_unit(&self) -> Option<BackupSourceUnit<'_>> {
        self.0.current_unit()
    }
    pub fn read_current(&mut self, output: &mut [u8]) -> BackupResult<usize> {
        self.0.read_current(output)
    }
    pub fn statistics(&self) -> BackupSourceStatistics {
        self.0.statistics()
    }
}

impl BackupImageSource for SQLiteNativeBackupImage {
    fn reuse_current(
        &mut self,
        parent: uqa_storage::backup::UnitFingerprint,
    ) -> BackupResult<bool> {
        self.0.reuse_current(parent)
    }
    fn cut(&self) -> BackupCut {
        self.cut()
    }
    fn stored_catalog_text(
        &self,
        field: BackupCatalogField<'_>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> BackupResult<Option<BackupCatalogTextInput>> {
        self.0.stored_catalog_text(field, limits, control)
    }
    fn advance(&mut self, maximum_positions: usize) -> BackupResult<BackupSourceStep> {
        self.advance(maximum_positions)
    }
    fn current_unit(&self) -> Option<BackupSourceUnit<'_>> {
        self.current_unit()
    }
    fn read_current(&mut self, output: &mut [u8]) -> BackupResult<usize> {
        self.read_current(output)
    }
    fn statistics(&self) -> BackupSourceStatistics {
        self.statistics()
    }
}
