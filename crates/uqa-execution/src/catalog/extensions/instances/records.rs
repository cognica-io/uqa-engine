//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One private candidate per invocation. Provider writes stay in the SQL
//! transaction. A memory root replaces the current root only at completion.

use super::super::runtime::models::{
    EvaluatedBatch, ModelControl, ModelHost, ModelOutputType, PageWriter, Read, RecordSource,
    RecordTarget,
};
use super::{error, ExtensionPublication, StoredModelInstance};
use crate::{catalog::CatalogReadView, storage_errors::storage_error};
use uqa_core::{catalog_identity::DatabaseId, Value};
use uqa_sql::{
    catalog::extensions::models::{FieldDomain, ModelField},
    SQLError,
};
use uqa_storage::{
    model_records::{MemoryModelRecords, ModelNamespace, ModelStore, ModelWrite},
    PersistentStorageSession,
};

pub(super) enum Records {
    Memory(MemoryModelRecords),
    Persistent {
        writer: PersistentStorageSession,
        snapshot: crate::catalog::CatalogRecordSnapshot,
        reader: Option<PersistentStorageSession>,
    },
}

fn store(session: &PersistentStorageSession) -> Result<&dyn ModelStore, SQLError> {
    session
        .backend
        .model_store()
        .ok_or_else(|| error("0A000", "storage provider does not support model records"))
}

pub(super) fn namespace(row: &StoredModelInstance) -> Result<ModelNamespace, SQLError> {
    ModelNamespace::new(row.object_id, row.storage_generation)
        .map_err(|error| super::error("XX001", error.to_string()))
}

impl Records {
    pub(super) fn current(registry: &dyn ExtensionPublication) -> Self {
        registry.named_tuple_storage().map_or_else(
            || Self::Memory(registry.memory_model_records()),
            |writer| Self::Persistent {
                writer,
                snapshot: registry.catalog_record_snapshot(),
                reader: None,
            },
        )
    }

    pub(super) fn publish(self, registry: &dyn ExtensionPublication) {
        if let Self::Memory(records) = self {
            registry.publish_model_records(records);
        }
    }

    pub(super) fn retire(
        &mut self,
        row: &StoredModelInstance,
        registry: &dyn ExtensionPublication,
    ) -> Result<(), SQLError> {
        let owner = namespace(row)?;
        let control = registry.model_resources()?;
        match self {
            Self::Memory(records) => records.apply(owner, ModelWrite::Retire, &control),
            Self::Persistent { writer, .. } => {
                store(writer)?.apply(owner, ModelWrite::Retire, &control)
            }
        }
        .map_err(|err| storage_error("retire data model", &err))
    }

    pub(super) fn source(&mut self) -> Result<RecordSource<'_>, SQLError> {
        Ok(match self {
            Self::Memory(records) => RecordSource::Memory(records),
            Self::Persistent {
                writer,
                snapshot,
                reader,
            } => {
                if reader.is_none() && writer.backend.transaction_model().is_versioned() {
                    *reader = Some(snapshot.retain(writer.backend.as_ref())?);
                }
                RecordSource::Persistent(store(reader.as_ref().unwrap_or(writer))?)
            }
        })
    }

    fn target(&mut self) -> Result<RecordTarget<'_>, SQLError> {
        Ok(match self {
            Self::Memory(records) => RecordTarget::Memory(records),
            Self::Persistent { writer, reader, .. } => {
                // Rebind the next read to the private root produced by this batch.
                *reader = None;
                RecordTarget::Persistent(store(writer)?)
            }
        })
    }
}

pub(super) struct Host<'a> {
    pub records: Records,
    pub source: ModelNamespace,
    pub target: ModelNamespace,
    pub package: &'a str,
    pub catalog: &'a CatalogReadView,
    pub database: DatabaseId,
}

impl ModelHost for Host<'_> {
    fn output_type(
        &self,
        key: uqa_sql::catalog::extensions::TypeExportKey,
        control: &ModelControl,
    ) -> Result<Option<ModelOutputType>, SQLError> {
        let production = control.production();
        let shell = self
            .catalog
            .model_field_type(self.package, key, &production)?;
        let identity =
            uqa_core::extensions::ExtensionTypeIdentity::new(self.database, shell.object_id)
                .map_err(|_| error("XX001", "invalid model result type identity"))?;
        Ok(Some(ModelOutputType {
            registry: self.catalog.snapshot().definitions.packages.clone(),
            package: production.copy_text(self.package)?,
            key,
            identity,
        }))
    }

    fn check_value(
        &self,
        field: &ModelField,
        value: &Value,
        control: &ModelControl,
    ) -> Result<(), SQLError> {
        let invalid = || {
            error(
                "42804",
                format!("invalid value for model field \"{}\"", field.name),
            )
        };
        let production = control.production();
        match (&field.domain, value) {
            (FieldDomain::Export(key), Value::Extension(value)) => {
                let shell = self
                    .catalog
                    .extension_owner(self.database, value, &production)?;
                let input = shell
                    .definition
                    .as_ref()
                    .ok_or_else(invalid)?
                    .metadata
                    .io
                    .input;
                let packages = &self.catalog.snapshot().definitions.packages;
                let selected = self.catalog.type_function_export(input)?;
                if selected.extension.package().key != self.package
                    || selected.descriptor.id != *key
                {
                    return Err(invalid());
                }
                let layout = packages
                    .type_runtime(self.package, *key, value.identity().ty)
                    .map_err(|_| invalid())?
                    .layout(value.identity().format)
                    .map_err(|_| invalid())?;
                layout
                    .check_length(value.payload().len())
                    .map_err(|_| invalid())?;
            }
            (FieldDomain::Export(_), _) => return Err(invalid()),
            (domain, _) => {
                let declared = domain.builtin_type().ok_or_else(invalid)?;
                let actual = uqa_sql::params::dense_value_type(&declared, value)?;
                let target = actual.as_ref().unwrap_or(&declared);
                // Integer and floating carriers can represent several SQL widths.
                // A declared field must admit the original value without a lossy conversion.
                let checked =
                    uqa_sql::assignment::conversion::convert_value_to_column_type_with_control(
                        production.copy_value(value)?,
                        target,
                        &production,
                    )?;
                if std::mem::discriminant(value) != std::mem::discriminant(&*checked)
                    || value != &*checked
                {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }

    fn read(&mut self, _: Read<'_>, page: &mut PageWriter<'_>) -> Result<(), SQLError> {
        page.fill(self.source, self.records.source()?)
    }

    fn stage(&mut self, batch: EvaluatedBatch<'_>) -> Result<(), SQLError> {
        batch.stage(self.target, self.records.target()?)
    }
}
