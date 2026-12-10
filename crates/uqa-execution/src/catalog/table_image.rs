//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native table image input joins evaluated Storage owners with named SQL value indexes.

use super::index::value::{MemoryValueIndexesBuilder, ValueIndexes};
use std::{io::Read, sync::Arc};
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    DocId, TupleLocation,
};
use uqa_storage::{
    backup::{DecodedMemoryTableUnit, MemoryImageName},
    diskann_index::build::DiskANNTemporaryBudget,
    document_store::{
        identifiers::DocumentIdNamespace, MemoryDocumentStore, MemoryDocumentStoreBuilder,
    },
    inverted_index::{AnalyzerDefault, RetainedInvertedIndexBuilder},
    memory_capture::MemoryCaptureRegistry,
    mvcc::{HeapRetirements, MemoryTupleVersions},
    read_control::StorageReadControl,
    vector_index::{MemoryVectorIndexesBuilder, VectorIndexes},
    MemoryInvertedIndex, StorageBackendError, StorageBackendResult,
};

mod value_input;
use value_input::ValueInput;

/// Privately reconstructed writable data. Definitions, image membership, logical catalog closure and publication are separate owners; no SQL, analyzer or vector construction runs during this assembly.
pub struct MemoryTableData {
    pub last_tuple_location: Option<uqa_storage::TupleLocation>,
    pub documents: MemoryDocumentStore,
    pub tuple_versions: MemoryTupleVersions,
    pub heap_retirements: HeapRetirements,
    pub text: MemoryInvertedIndex,
    pub vectors: VectorIndexes,
    pub values: ValueIndexes,
}

/// The image reader supplies ordered table components. A failed component consumes the complete candidate, including every previously decoded row and index registration.
pub struct MemoryTableDataInput {
    documents: ComponentInput<MemoryDocumentStoreBuilder>,
    text: ComponentInput<RetainedInvertedIndexBuilder>,
    tuple_versions: ComponentInput<MemoryTupleVersions, TupleLocation>,
    heap_retirements: ComponentInput<HeapRetirements, TupleLocation>,
    tuple_namespace: Option<DocumentIdNamespace>,
    vectors: VectorInput,
    values: ValueInput,
    control: StorageReadControl,
    value_limit: usize,
    temporary: DiskANNTemporaryBudget,
}

enum VectorInput {
    Ready(MemoryVectorIndexesBuilder),
    Reading {
        field: MemoryImageName,
        input: ImageDecoder<MemoryVectorIndexesBuilder, StorageBackendError>,
    },
}

enum ComponentInput<T, K = DocId> {
    Ready(T),
    Reading {
        id: K,
        input: ImageDecoder<T, StorageBackendError>,
    },
}

impl<T, K: Copy + Eq> ComponentInput<T, K> {
    fn read(
        self,
        id: K,
        reader: &mut dyn Read,
        window: ImageDecodeWindow,
        begin: impl FnOnce(T, K) -> StorageBackendResult<ImageDecoder<T, StorageBackendError>>,
    ) -> StorageBackendResult<(Self, bool)> {
        let mut input = match self {
            Self::Ready(component) => begin(component, id)?,
            Self::Reading {
                id: selected,
                input,
            } if id == selected => input,
            Self::Reading { .. } => {
                return Err(invalid(
                    "table component input changed its selected identity",
                ))
            }
        };
        Ok(match input.advance(reader, window)? {
            Some(component) => (Self::Ready(component), true),
            None => (Self::Reading { id, input }, false),
        })
    }
}

impl MemoryTableDataInput {
    pub fn new<'a>(
        default: AnalyzerDefault,
        fields: impl IntoIterator<
            Item = StorageBackendResult<(
                &'a str,
                Arc<uqa_analysis::CompiledAnalyzer>,
                Arc<uqa_analysis::CompiledAnalyzer>,
            )>,
        >,
        registry: &MemoryCaptureRegistry,
        control: &StorageReadControl,
        value_limit: usize,
        temporary: &DiskANNTemporaryBudget,
    ) -> StorageBackendResult<Self> {
        let text = RetainedInvertedIndexBuilder::from_revisions(default, fields, control)?;
        Ok(Self::with_text(
            text,
            registry,
            control,
            value_limit,
            temporary,
        ))
    }

    /// Populate historical field bindings through the caller's retained work channel before admitting any data component.
    pub async fn new_from<'a>(
        default: AnalyzerDefault,
        fields: impl IntoIterator<
            Item = StorageBackendResult<(
                &'a str,
                Arc<uqa_analysis::CompiledAnalyzer>,
                Arc<uqa_analysis::CompiledAnalyzer>,
            )>,
        >,
        registry: &MemoryCaptureRegistry,
        control: &StorageReadControl,
        value_limit: usize,
        temporary: &DiskANNTemporaryBudget,
        input: &mut uqa_core::image_io::AsyncImageInput<'_>,
    ) -> StorageBackendResult<Self> {
        let text =
            RetainedInvertedIndexBuilder::from_revisions_from(default, fields, control, input)
                .await?;
        Ok(Self::with_text(
            text,
            registry,
            control,
            value_limit,
            temporary,
        ))
    }

    fn with_text(
        text: RetainedInvertedIndexBuilder,
        registry: &MemoryCaptureRegistry,
        control: &StorageReadControl,
        value_limit: usize,
        temporary: &DiskANNTemporaryBudget,
    ) -> Self {
        Self {
            documents: ComponentInput::Ready(MemoryDocumentStoreBuilder::new(control)),
            text: ComponentInput::Ready(text),
            tuple_versions: ComponentInput::Ready(MemoryTupleVersions::new(control.memory())),
            heap_retirements: ComponentInput::Ready(HeapRetirements::new(control.memory())),
            tuple_namespace: None,
            vectors: VectorInput::Ready(MemoryVectorIndexesBuilder::new(registry, control)),
            values: ValueInput::Ready(MemoryValueIndexesBuilder::new(registry, control)),
            control: control.clone(),
            value_limit,
            temporary: temporary.clone(),
        }
    }

    /// Bind document reconstruction to the selected table header before consuming its ordered data units.
    pub fn with_tuple_locations(
        mut self,
        generation: [u8; 16],
        last: Option<uqa_storage::TupleLocation>,
    ) -> StorageBackendResult<Self> {
        let ComponentInput::Ready(documents) = self.documents else {
            return Err(invalid("document input has already started"));
        };
        self.documents = ComponentInput::Ready(documents.with_tuple_locations(generation, last)?);
        Ok(self)
    }

    /// Bind both document allocation and independently retained marks to the captured physical table.
    pub fn with_tuple_namespace(
        self,
        table: DocumentIdNamespace,
        last: Option<TupleLocation>,
    ) -> StorageBackendResult<Self> {
        let mut data = self.with_tuple_locations(table.generation, last)?;
        let ComponentInput::Ready(versions) = &mut data.tuple_versions else {
            return Err(invalid("tuple mark input has already started"));
        };
        versions.restore_allocation(table, last)?;
        data.tuple_namespace = Some(table);
        Ok(data)
    }

    /// Consume one complete native data image. The surrounding Storage image reader owns address order and required metadata admission; native component decoders reject duplicate identities and invalid or trailing payload bytes.
    pub fn read(
        mut self,
        unit: &DecodedMemoryTableUnit,
        reader: &mut dyn Read,
    ) -> StorageBackendResult<Self> {
        loop {
            let (next, complete) = self.advance(
                unit,
                reader,
                ImageDecodeWindow {
                    bytes: 16384,
                    steps: 64,
                },
            )?;
            self = next;
            if complete {
                return Ok(self);
            }
        }
    }

    /// Advance the selected data component. Native grammars, physical preparation and named source registration retain this call's byte/poll bounds and require the same address until complete.
    pub fn advance(
        mut self,
        unit: &DecodedMemoryTableUnit,
        reader: &mut dyn Read,
        window: ImageDecodeWindow,
    ) -> StorageBackendResult<(Self, bool)> {
        self.control.check()?;
        if window.bytes == 0 || window.steps == 0 {
            return Err(invalid(
                "table input requires a nonzero byte and poll window",
            ));
        }
        if !matches!(self.tuple_versions, ComponentInput::Ready(_))
            && !matches!(unit, DecodedMemoryTableUnit::TupleMark(_))
        {
            return Err(invalid("tuple mark input has not completed"));
        }
        if !matches!(self.heap_retirements, ComponentInput::Ready(_))
            && !matches!(unit, DecodedMemoryTableUnit::TupleRetirement(_))
        {
            return Err(invalid("heap retirement input has not completed"));
        }
        if self.values.reading() {
            return self.advance_values(unit, reader, window);
        }
        if matches!(self.vectors, VectorInput::Reading { .. }) {
            return self.advance_vector(unit, reader, window);
        }
        if !matches!(self.text, ComponentInput::Ready(_))
            && !matches!(unit, DecodedMemoryTableUnit::Text(_))
        {
            return Err(invalid("text document input has not completed"));
        }
        if !matches!(self.documents, ComponentInput::Ready(_))
            && !matches!(unit, DecodedMemoryTableUnit::Document(_))
        {
            return Err(invalid("document input has not completed"));
        }
        let complete = match unit {
            DecodedMemoryTableUnit::Metadata(_) => {
                return Err(invalid("table metadata is not a data component"));
            }
            DecodedMemoryTableUnit::Document(id) => {
                let (documents, complete) = self.documents.read(
                    *id,
                    reader,
                    window,
                    MemoryDocumentStoreBuilder::document_input,
                )?;
                self.documents = documents;
                complete
            }
            DecodedMemoryTableUnit::Text(id) => {
                let (text, complete) = self.text.read(
                    *id,
                    reader,
                    window,
                    RetainedInvertedIndexBuilder::document_input,
                )?;
                self.text = text;
                complete
            }
            DecodedMemoryTableUnit::Vector(field) => {
                let VectorInput::Ready(vectors) = self.vectors else {
                    unreachable!("pending vector input was handled above")
                };
                self.vectors = VectorInput::Reading {
                    field: field.clone(),
                    input: vectors.image_input(field.clone(), &self.temporary)?,
                };
                return self.advance_vector(unit, reader, window);
            }
            DecodedMemoryTableUnit::TupleMark(location) => {
                let table = self
                    .tuple_namespace
                    .ok_or_else(|| invalid("tuple mark has no table namespace"))?;
                let (marks, complete) =
                    self.tuple_versions
                        .read(*location, reader, window, |marks, location| {
                            marks.image_input(table, location, &self.control)
                        })?;
                self.tuple_versions = marks;
                complete
            }
            DecodedMemoryTableUnit::ValueIndex { .. } => {
                return self.advance_values(unit, reader, window)
            }
            DecodedMemoryTableUnit::TupleRetirement(location) => {
                let table = self
                    .tuple_namespace
                    .ok_or_else(|| invalid("retired heap slot has no table namespace"))?;
                let ComponentInput::Ready(versions) = &self.tuple_versions else {
                    return Err(invalid("tuple mark input has not completed"));
                };
                versions.check_image_location(table, *location)?;
                let (retirements, complete) =
                    self.heap_retirements
                        .read(*location, reader, window, |rows, location| {
                            rows.image_input(location, &self.control)
                        })?;
                self.heap_retirements = retirements;
                complete
            }
        };
        self.control.check()?;
        Ok((self, complete))
    }

    fn advance_vector(
        mut self,
        unit: &DecodedMemoryTableUnit,
        reader: &mut dyn Read,
        window: ImageDecodeWindow,
    ) -> StorageBackendResult<(Self, bool)> {
        let VectorInput::Reading {
            field: selected,
            mut input,
        } = self.vectors
        else {
            unreachable!("selected vector input")
        };
        if !matches!(unit, DecodedMemoryTableUnit::Vector(field) if field == &selected) {
            return Err(invalid("vector input changed its selected field"));
        }
        if let Some(vectors) = input.advance(reader, window)? {
            self.vectors = VectorInput::Ready(vectors);
            self.control.check()?;
            Ok((self, true))
        } else {
            self.vectors = VectorInput::Reading {
                field: selected,
                input,
            };
            Ok((self, false))
        }
    }

    fn advance_values(
        mut self,
        unit: &DecodedMemoryTableUnit,
        reader: &mut dyn Read,
        window: ImageDecodeWindow,
    ) -> StorageBackendResult<(Self, bool)> {
        let (values, complete) = self
            .values
            .advance(unit, reader, window, self.value_limit)?;
        self.values = values;
        self.control.check()?;
        Ok((self, complete))
    }

    pub fn finish(self) -> StorageBackendResult<MemoryTableData> {
        let value = self;
        value.control.check()?;
        let ComponentInput::Ready(documents) = value.documents else {
            return Err(invalid("document input has not completed"));
        };
        let ComponentInput::Ready(text) = value.text else {
            return Err(invalid("text document input has not completed"));
        };
        let ComponentInput::Ready(mut tuple_versions) = value.tuple_versions else {
            return Err(invalid("tuple mark input has not completed"));
        };
        let ComponentInput::Ready(retirements) = value.heap_retirements else {
            return Err(invalid("heap retirement input has not completed"));
        };
        if let Some(table) = value.tuple_namespace {
            tuple_versions.restore_allocation(table, documents.last_tuple_location())?;
        }
        Ok(MemoryTableData {
            heap_retirements: retirements
                .into_mutation_budget(&uqa_core::memory::MemoryBudget::new(usize::MAX)),
            tuple_versions: tuple_versions
                .into_mutation_budget(&uqa_core::memory::MemoryBudget::new(usize::MAX)),
            last_tuple_location: documents.last_tuple_location(),
            documents: documents.finish()?,
            text: text.finish_writable()?,
            vectors: match value.vectors {
                VectorInput::Ready(vectors) => vectors.finish()?,
                VectorInput::Reading { .. } => {
                    return Err(invalid("vector input has not completed"))
                }
            },
            values: value.values.finish()?,
        })
    }
}

fn invalid(message: &'static str) -> StorageBackendError {
    StorageBackendError::Other(message.into())
}

fn sql_error(error: uqa_sql::SQLError) -> StorageBackendError {
    StorageBackendError::backend("table evaluated image", error)
}

#[cfg(test)]
mod tests;
