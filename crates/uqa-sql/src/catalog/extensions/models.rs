//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Model schemas and layout contracts live in the sealed package descriptor.
//! These declarations are sufficient to bind a scan without starting an invocation.

use super::{ExtensionRegistry, PackageError, RegisteredExtension, TypeExportKey};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

mod validation;

mod planning;
pub use planning::*;

macro_rules! identities {
    ($($id:ident),+ $(,)?) => {
        $(
            #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
            #[serde(transparent)]
            pub struct $id(pub NonZeroU32);
        )+
    };
}

identities!(
    ModelExportKey,
    ModelFormatID,
    SectionID,
    OperationID,
    AccessPathID
);

/// Model keys have package scope. Operation and section identities belong to
/// the model and are independent of the names used in an SQL statement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelExport {
    pub id: ModelExportKey,
    pub name: String,
    pub semantic_revision: String,
    pub limits: ModelLimits,
    pub formats: Vec<ModelFormat>,
    pub default_format: ModelFormatID,
    #[serde(default)]
    pub migrations: Vec<ModelMigration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelLimits {
    pub configuration_bytes: NonZeroU32,
    pub invocation_bytes: NonZeroU32,
    pub batch_rows: NonZeroU32,
    pub batch_bytes: NonZeroU32,
    pub steps: NonZeroU32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelMigration {
    pub from: ModelFormatID,
    pub to: ModelFormatID,
}

/// A format selects the complete storage and SQL contract. Changing the type
/// of a stored value requires an explicit migration between two formats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelFormat {
    pub id: ModelFormatID,
    pub sections: Vec<Section>,
    pub operations: Vec<ModelOperation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Section {
    pub id: SectionID,
    pub kind: SectionKind,
    pub key_bytes: NonZeroU32,
    pub value_bytes: NonZeroU32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionKind {
    Entities,
    Index,
    Metadata,
    Counter,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelOperation {
    pub id: OperationID,
    pub name: String,
    pub arguments: Vec<ModelField>,
    pub effect: OperationEffect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documents: Option<DocumentProjection>,
}

/// An explicit, total entity-to-document mapping for a named population.
/// The projection must yield strictly increasing document identities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentProjection {
    pub population: String,
    pub mapping: String,
}

/// All scans expose the same row type regardless of the selected access path.
/// Commands return a single typed result and cannot appear in a row source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OperationEffect {
    Scan {
        columns: Vec<ModelField>,
        paths: Vec<AccessPath>,
        default_path: AccessPathID,
    },
    Command {
        result: ModelField,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelField {
    pub name: String,
    pub domain: FieldDomain,
    pub nullable: bool,
}

/// An extension type refers to a package export. Database OIDs are assigned
/// at installation and never enter the portable manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FieldDomain {
    Builtin(u32),
    Export(TypeExportKey),
    Vector(NonZeroU32),
    Tensor(NonZeroU32),
}

impl FieldDomain {
    /// Resolve a model field without a database. A local export needs its installed shell.
    pub fn builtin_type(self) -> Option<std::borrow::Cow<'static, crate::ColumnType>> {
        use crate::ColumnType;
        use std::borrow::Cow;
        match self {
            Self::Builtin(oid) => {
                crate::catalog::type_metadata::builtin_scalar_type(oid).map(Cow::Borrowed)
            }
            Self::Export(_) => None,
            Self::Vector(dimensions) => Some(Cow::Owned(ColumnType::Vector(dimensions.get()))),
            Self::Tensor(dimensions) => Some(Cow::Owned(ColumnType::Tensor(dimensions.get()))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessPath {
    pub id: AccessPathID,
    pub section: SectionID,
    /// Ordered output positions, starting at zero. Empty means no order promise.
    #[serde(default)]
    pub ordering: Vec<OrderedColumn>,
    /// Arguments which must be bound before the scan starts.
    #[serde(default)]
    pub required_arguments: Vec<u32>,
    /// Upper bound for one complete invocation, including duplicate rows.
    pub maximum_rows: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderedColumn {
    pub position: u32,
    pub descending: bool,
    pub nulls_first: bool,
}

impl ModelExport {
    pub fn format(&self, id: ModelFormatID) -> Option<&ModelFormat> {
        self.formats.iter().find(|format| format.id == id)
    }

    pub fn migration(&self, from: ModelFormatID, to: ModelFormatID) -> Option<ModelMigration> {
        self.migrations
            .iter()
            .find(|edge| edge.from == from && edge.to == to)
            .copied()
    }

    pub(super) fn normalize(&mut self) {
        self.migrations.sort_unstable();
        self.formats.sort_unstable_by_key(|format| format.id);
        for format in &mut self.formats {
            format.sections.sort_unstable_by_key(|s| s.id);
            format.operations.sort_unstable_by_key(|op| op.id);
            for op in &mut format.operations {
                if let OperationEffect::Scan { paths, .. } = &mut op.effect {
                    paths.sort_unstable_by_key(|path| path.id);
                    for path in paths {
                        path.required_arguments.sort_unstable();
                    }
                }
            }
        }
    }
}

impl ModelFormat {
    /// An existing operation may change its SQL name or physical access paths.
    /// Stored calls and grants bind its ID, argument domains and result shape.
    pub fn preserves_operation(&self, previous: &ModelOperation) -> bool {
        let Some(current) = self.operation(previous.id) else {
            return false;
        };
        previous.arguments == current.arguments
            && match (&previous.effect, &current.effect) {
                (
                    OperationEffect::Scan {
                        columns: before, ..
                    },
                    OperationEffect::Scan { columns: after, .. },
                ) => before == after,
                (
                    OperationEffect::Command { result: before },
                    OperationEffect::Command { result: after },
                ) => before == after,
                _ => false,
            }
    }

    pub fn preserves_scans(&self, previous: &Self) -> bool {
        previous.operations.iter().all(|operation| {
            !matches!(operation.effect, OperationEffect::Scan { .. })
                || self.preserves_operation(operation)
        })
    }

    pub fn section(&self, id: SectionID) -> Option<&Section> {
        self.sections.iter().find(|s| s.id == id)
    }
    pub fn operation(&self, id: OperationID) -> Option<&ModelOperation> {
        self.operations.iter().find(|op| op.id == id)
    }
    pub fn resolve_operation(&self, name: &str) -> Option<&ModelOperation> {
        self.operations.iter().find(|op| op.name == name)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ResolvedModelExport<'a> {
    pub extension: &'a RegisteredExtension,
    pub descriptor: &'a ModelExport,
}

impl ExtensionRegistry {
    pub fn model_exports(&self) -> impl Iterator<Item = ResolvedModelExport<'_>> {
        self.available().flat_map(|extension| {
            extension
                .definition()
                .models
                .iter()
                .map(move |descriptor| ResolvedModelExport {
                    extension,
                    descriptor,
                })
        })
    }

    pub fn model_export(
        &self,
        package: &str,
        id: ModelExportKey,
    ) -> Option<ResolvedModelExport<'_>> {
        let (name, offset) = self.export_index.get(package)?.models.get(&id)?;
        let extension = self.get(name)?;
        Some(ResolvedModelExport {
            extension,
            descriptor: extension.definition().models.get(*offset)?,
        })
    }
}
