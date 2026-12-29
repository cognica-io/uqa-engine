//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Table lifecycle properties and borrowed field names in an extensible tagged wire representation.

use crate::{
    image_io::{ImageRead, ImageReader},
    read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};
use std::io::Read;
use uqa_core::{
    image_io::{
        decode_image,
        tagged::{
            expect_wire, read_bool, read_bytes, read_bytes_exact, read_field_header, read_text,
            read_text_list, read_u128, read_u32, read_u8, skip_unknown_field, FieldHeader,
            TaggedBuf, WireType,
        },
        AsyncImageInput, ImageDecoder,
    },
    memory::Budgeted,
};

const MAGIC: &[u8; 8] = b"UQAMTM01";

const TAG_OBJECT_ID: u16 = 1;
const TAG_STORAGE_GENERATION: u16 = 2;
const TAG_CATALOG_OIDS: u16 = 3;
const TAG_PERSISTENCE: u16 = 4;
const TAG_ON_COMMIT: u16 = 5;
const TAG_COLUMNS_DECLARED: u16 = 6;
const TAG_MAPS_INTEGER_KEYS: u16 = 7;
const TAG_STATISTICS_LOADED: u16 = 8;
const TAG_STATISTICS_DIRTY: u16 = 9;
const TAG_NEXT_ID: u16 = 10;
const TAG_FTS_FIELDS: u16 = 11;
const TAG_ANALYZER: u16 = 12;
const TAG_ROW_TYPE_ARRAY_NAME: u16 = 13;
const TAG_LAST_TUPLE_LOCATION: u16 = 14;
const TAG_ROW_SECURITY: u16 = 15;
const TAG_STORAGE_OPTIONS: u16 = 16;

const OID_TAG_RELATION: u16 = 1;
const OID_TAG_ROW_TYPE: u16 = 2;
const OID_TAG_ARRAY_TYPE: u16 = 3;
const OID_TAG_RULE: u16 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryRelationIdentities {
    pub relation: u32,
    pub row_type: Option<u32>,
    pub array_type: Option<u32>,
    pub rule: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryTableStatistics {
    pub loaded: bool,
    pub dirty: bool,
}

/// Primitive table properties at the selected cut. Persistence is 0 (permanent) or 1 (unlogged); on-commit is 0 (preserve), 1 (delete rows) or 2 (drop). SQL definitions and evaluated data have their own companion units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryTableProperties {
    pub object_id: [u8; 16],
    pub storage_generation: [u8; 16],
    pub catalog_oids: Option<MemoryRelationIdentities>,
    pub persistence: u8,
    pub on_commit: u8,
    pub columns_declared: bool,
    pub maps_integer_keys: bool,
    pub statistics: MemoryTableStatistics,
    pub next_id: u128,
    pub last_tuple_location: Option<crate::TupleLocation>,
    /// The image must contain the table's row-security definition.
    pub has_row_security: bool,
}

/// Borrowed durable properties. Names, analyzer configuration and the optional array-type name retain their exact bytes and order, including an explicitly present empty name.
pub struct MemoryTableMetadata<'a> {
    pub properties: MemoryTableProperties,
    pub fts_fields: &'a [String],
    pub storage_options: &'a [String],
    pub analyzer: &'a [u8],
    pub row_type_array_name: Option<&'a str>,
}

/// Privately reconstructed properties. Every variable payload and collection node retains its decoding allowance; publication and cross-catalog validation remain with the restored table owner.
pub struct DecodedMemoryTableMetadata {
    pub properties: MemoryTableProperties,
    pub fts_fields: Budgeted<Vec<String>>,
    pub storage_options: Budgeted<Vec<String>>,
    pub analyzer: Budgeted<Vec<u8>>,
    pub row_type_array_name: Budgeted<Option<String>>,
}

fn invalid() -> StorageBackendError {
    StorageBackendError::Other("invalid memory table metadata image".into())
}

/// Initialize bounded output without visiting fields or copying analyzer/configuration payloads.
pub fn memory_table_metadata_reader<'a>(
    value: MemoryTableMetadata<'a>,
    control: &'a StorageReadControl,
) -> StorageBackendResult<ImageReader<'a>> {
    control.check()?;
    let properties = value.properties;
    if properties.persistence > 1 || properties.on_commit > 2 {
        return Err(invalid());
    }
    let field_count = 9u64
        + u64::from(properties.has_row_security)
        + u64::from(properties.last_tuple_location.is_some())
        + u64::from(properties.catalog_oids.is_some())
        + u64::from(!value.fts_fields.is_empty())
        + u64::from(!value.storage_options.is_empty())
        + u64::from(!value.analyzer.is_empty())
        + u64::from(value.row_type_array_name.is_some());

    let mut buf = TaggedBuf::<256>::new();
    buf.put_raw(MAGIC);
    buf.put_count(field_count);
    buf.put_bytes(TAG_OBJECT_ID, true, &properties.object_id);
    buf.put_bytes(TAG_STORAGE_GENERATION, true, &properties.storage_generation);
    if let Some(oids) = properties.catalog_oids {
        let nested_count = 1u64
            + u64::from(oids.row_type.is_some())
            + u64::from(oids.array_type.is_some())
            + u64::from(oids.rule.is_some());
        buf.put_record_header(TAG_CATALOG_OIDS, true, nested_count);
        buf.put_u32(OID_TAG_RELATION, true, oids.relation);
        if let Some(row_type) = oids.row_type {
            buf.put_u32(OID_TAG_ROW_TYPE, true, row_type);
        }
        if let Some(array_type) = oids.array_type {
            buf.put_u32(OID_TAG_ARRAY_TYPE, true, array_type);
        }
        if let Some(rule) = oids.rule {
            buf.put_u32(OID_TAG_RULE, true, rule);
        }
    }
    buf.put_u8(TAG_PERSISTENCE, true, properties.persistence);
    buf.put_u8(TAG_ON_COMMIT, true, properties.on_commit);
    buf.put_bool(TAG_COLUMNS_DECLARED, true, properties.columns_declared);
    buf.put_bool(TAG_MAPS_INTEGER_KEYS, true, properties.maps_integer_keys);
    buf.put_bool(TAG_STATISTICS_LOADED, true, properties.statistics.loaded);
    buf.put_bool(TAG_STATISTICS_DIRTY, true, properties.statistics.dirty);
    buf.put_u128(TAG_NEXT_ID, true, properties.next_id);

    ImageReader::new(
        Output {
            value,
            buf,
            buf_offset: 0,
            payload: &[],
            payload_offset: 0,
            stage: OutputStage::Names(TextList::Fields, None),
            control,
        },
        control,
    )
}

#[derive(Clone, Copy)]
enum TextList {
    Fields,
    Options,
}

#[derive(Clone, Copy)]
enum OutputStage {
    Names(TextList, Option<usize>),
    Analyzer,
    RowTypeArrayName,
    LastTupleLocation,
    RowSecurity,
    Done,
}

struct Output<'a> {
    value: MemoryTableMetadata<'a>,
    buf: TaggedBuf<256>,
    buf_offset: usize,
    payload: &'a [u8],
    payload_offset: usize,
    stage: OutputStage,
    control: &'a StorageReadControl,
}

impl Output<'_> {
    fn advance(&mut self) -> bool {
        self.buf = TaggedBuf::new();
        self.buf_offset = 0;
        self.payload = &[];
        self.payload_offset = 0;
        loop {
            match self.stage {
                OutputStage::Names(list, index) => {
                    let (tag, items, next) = match list {
                        TextList::Fields => {
                            (TAG_FTS_FIELDS, self.value.fts_fields, OutputStage::Analyzer)
                        }
                        TextList::Options => (
                            TAG_STORAGE_OPTIONS,
                            self.value.storage_options,
                            OutputStage::Done,
                        ),
                    };
                    if let Some(index) = index {
                        if let Some(item) = items.get(index) {
                            self.buf.put_count(item.len() as u64);
                            self.payload = item.as_bytes();
                            self.stage = OutputStage::Names(list, Some(index + 1));
                            return true;
                        }
                    } else if !items.is_empty() {
                        self.buf
                            .put_bytes_list_header(tag, true, items.len() as u64);
                        self.stage = OutputStage::Names(list, Some(0));
                        return true;
                    }
                    self.stage = next;
                }
                OutputStage::Analyzer => {
                    self.stage = OutputStage::RowTypeArrayName;
                    if !self.value.analyzer.is_empty() {
                        self.buf.put_header(TAG_ANALYZER, true, WireType::Bytes);
                        self.buf.put_count(self.value.analyzer.len() as u64);
                        self.payload = self.value.analyzer;
                        return true;
                    }
                }
                OutputStage::RowTypeArrayName => {
                    self.stage = OutputStage::LastTupleLocation;
                    if let Some(name) = self.value.row_type_array_name {
                        self.buf
                            .put_header(TAG_ROW_TYPE_ARRAY_NAME, true, WireType::Bytes);
                        self.buf.put_count(name.len() as u64);
                        self.payload = name.as_bytes();
                        return true;
                    }
                }
                OutputStage::LastTupleLocation => {
                    self.stage = OutputStage::RowSecurity;
                    if let Some(location) = self.value.properties.last_tuple_location {
                        self.buf
                            .put_bytes(TAG_LAST_TUPLE_LOCATION, true, &location.to_le_bytes());
                        return true;
                    }
                }
                OutputStage::RowSecurity => {
                    self.stage = OutputStage::Names(TextList::Options, None);
                    if self.value.properties.has_row_security {
                        self.buf.put_bool(TAG_ROW_SECURITY, true, true);
                        return true;
                    }
                }
                OutputStage::Done => return false,
            }
        }
    }
}

impl ImageRead for Output<'_> {
    fn read(&mut self, output: &mut [u8]) -> StorageBackendResult<usize> {
        let mut written = 0;
        while written < output.len() {
            self.control.check()?;
            let (bytes, offset) = if self.buf_offset < self.buf.len() {
                (self.buf.as_slice(), &mut self.buf_offset)
            } else {
                (self.payload, &mut self.payload_offset)
            };
            let count = (bytes.len() - *offset).min(output.len() - written);
            output[written..written + count].copy_from_slice(&bytes[*offset..*offset + count]);
            written += count;
            *offset += count;
            if count == 0 && !self.advance() {
                break;
            }
        }
        Ok(written)
    }
}

/// Reconstruct one exact metadata image with admitted native payloads; reject malformed discriminants, truncated payloads and trailing bytes before returning it.
pub fn read_memory_table_metadata(
    reader: &mut dyn Read,
    control: &StorageReadControl,
) -> StorageBackendResult<Budgeted<DecodedMemoryTableMetadata>> {
    control.check()?;
    decode_image(
        reader,
        control.memory(),
        control.cancellation(),
        async |input| read_memory_table_metadata_from(input).await,
    )
}

/// Retain incomplete table header fields under the caller's current byte/poll limits.
pub fn memory_table_metadata_input(
    control: &StorageReadControl,
) -> StorageBackendResult<ImageDecoder<Budgeted<DecodedMemoryTableMetadata>, StorageBackendError>> {
    control.check()?;
    Ok(ImageDecoder::new(
        control.memory(),
        control.cancellation(),
        |mut reader| async move { read_memory_table_metadata_from(reader.input()).await },
    )?)
}

async fn read_catalog_oids(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
) -> StorageBackendResult<MemoryRelationIdentities> {
    expect_wire(header, WireType::Record)?;
    let nested_count = input.count().await?;
    let mut nested_prev = None;
    let mut relation = None;
    let mut row_type = None;
    let mut array_type = None;
    let mut rule = None;
    for _ in 0..nested_count {
        let nested = read_field_header(input, nested_prev).await?;
        nested_prev = Some(nested.tag);
        match nested.tag {
            OID_TAG_RELATION => relation = Some(read_u32(input, nested).await?),
            OID_TAG_ROW_TYPE => row_type = Some(read_u32(input, nested).await?),
            OID_TAG_ARRAY_TYPE => array_type = Some(read_u32(input, nested).await?),
            OID_TAG_RULE => rule = Some(read_u32(input, nested).await?),
            _ => skip_unknown_field(input, nested, 1).await?,
        }
    }
    let Some(relation) = relation else {
        return Err(invalid());
    };
    Ok(MemoryRelationIdentities {
        relation,
        row_type,
        array_type,
        rule,
    })
}

struct PartialTableMetadata {
    object_id: Option<[u8; 16]>,
    storage_generation: Option<[u8; 16]>,
    catalog_oids: Option<MemoryRelationIdentities>,
    persistence: Option<u8>,
    on_commit: Option<u8>,
    columns_declared: Option<bool>,
    maps_integer_keys: Option<bool>,
    statistics_loaded: Option<bool>,
    statistics_dirty: Option<bool>,
    next_id: Option<u128>,
    last_tuple_location: Option<crate::TupleLocation>,
    has_row_security: bool,
    fts_fields: Budgeted<Vec<String>>,
    storage_options: Budgeted<Vec<String>>,
    analyzer: Budgeted<Vec<u8>>,
    row_type_array_name: Budgeted<Option<String>>,
}

impl PartialTableMetadata {
    fn new(memory: &uqa_core::memory::MemoryBudget) -> Self {
        Self {
            object_id: None,
            storage_generation: None,
            catalog_oids: None,
            persistence: None,
            on_commit: None,
            columns_declared: None,
            maps_integer_keys: None,
            statistics_loaded: None,
            statistics_dirty: None,
            next_id: None,
            last_tuple_location: None,
            has_row_security: false,
            fts_fields: Budgeted::new(Vec::new(), memory.empty_reservation()),
            storage_options: Budgeted::new(Vec::new(), memory.empty_reservation()),
            analyzer: Budgeted::new(Vec::new(), memory.empty_reservation()),
            row_type_array_name: Budgeted::new(None, memory.empty_reservation()),
        }
    }

    fn finish(
        self,
        memory: uqa_core::memory::MemoryReservation,
    ) -> StorageBackendResult<Budgeted<DecodedMemoryTableMetadata>> {
        let (
            Some(object_id),
            Some(storage_generation),
            Some(persistence),
            Some(on_commit),
            Some(columns_declared),
            Some(maps_integer_keys),
            Some(loaded),
            Some(dirty),
            Some(next_id),
        ) = (
            self.object_id,
            self.storage_generation,
            self.persistence,
            self.on_commit,
            self.columns_declared,
            self.maps_integer_keys,
            self.statistics_loaded,
            self.statistics_dirty,
            self.next_id,
        )
        else {
            return Err(invalid());
        };
        Ok(Budgeted::new(
            DecodedMemoryTableMetadata {
                properties: MemoryTableProperties {
                    object_id,
                    storage_generation,
                    catalog_oids: self.catalog_oids,
                    persistence,
                    on_commit,
                    columns_declared,
                    maps_integer_keys,
                    statistics: MemoryTableStatistics { loaded, dirty },
                    next_id,
                    last_tuple_location: self.last_tuple_location,
                    has_row_security: self.has_row_security,
                },
                fts_fields: self.fts_fields,
                storage_options: self.storage_options,
                analyzer: self.analyzer,
                row_type_array_name: self.row_type_array_name,
            },
            memory,
        ))
    }
}

/// Decode the tagged table metadata grammar on an enclosing image continuation.
pub async fn read_memory_table_metadata_from(
    mut input: AsyncImageInput<'_>,
) -> StorageBackendResult<Budgeted<DecodedMemoryTableMetadata>> {
    input.cancellation.check()?;
    let memory = input
        .memory
        .reserve(size_of::<DecodedMemoryTableMetadata>())?;
    if &input.array::<8>().await? != MAGIC {
        return Err(invalid());
    }
    let field_count = input.count().await?;
    let mut previous_tag = None;
    let mut partial = PartialTableMetadata::new(input.memory);

    for _ in 0..field_count {
        let header = read_field_header(&mut input, previous_tag).await?;
        previous_tag = Some(header.tag);
        match header.tag {
            TAG_OBJECT_ID => {
                partial.object_id = Some(read_bytes_exact::<16>(&mut input, header).await?);
            }
            TAG_STORAGE_GENERATION => {
                partial.storage_generation =
                    Some(read_bytes_exact::<16>(&mut input, header).await?);
            }
            TAG_CATALOG_OIDS => {
                partial.catalog_oids = Some(read_catalog_oids(&mut input, header).await?);
            }
            TAG_PERSISTENCE => {
                let value = read_u8(&mut input, header).await?;
                if value > 1 {
                    return Err(invalid());
                }
                partial.persistence = Some(value);
            }
            TAG_ON_COMMIT => {
                let value = read_u8(&mut input, header).await?;
                if value > 2 {
                    return Err(invalid());
                }
                partial.on_commit = Some(value);
            }
            TAG_COLUMNS_DECLARED => {
                partial.columns_declared = Some(read_bool(&mut input, header).await?);
            }
            TAG_MAPS_INTEGER_KEYS => {
                partial.maps_integer_keys = Some(read_bool(&mut input, header).await?);
            }
            TAG_STATISTICS_LOADED => {
                partial.statistics_loaded = Some(read_bool(&mut input, header).await?);
            }
            TAG_STATISTICS_DIRTY => {
                partial.statistics_dirty = Some(read_bool(&mut input, header).await?);
            }
            TAG_LAST_TUPLE_LOCATION => {
                partial.last_tuple_location = Some(
                    crate::TupleLocation::from_le_bytes(
                        read_bytes_exact(&mut input, header).await?,
                    )
                    .ok_or_else(invalid)?,
                );
            }
            TAG_ROW_SECURITY => partial.has_row_security = read_bool(&mut input, header).await?,
            TAG_NEXT_ID => partial.next_id = Some(read_u128(&mut input, header).await?),
            TAG_FTS_FIELDS => partial.fts_fields = read_text_list(&mut input, header).await?,
            TAG_STORAGE_OPTIONS => {
                partial.storage_options = read_text_list(&mut input, header).await?;
            }
            TAG_ANALYZER => partial.analyzer = read_bytes(&mut input, header).await?,
            TAG_ROW_TYPE_ARRAY_NAME => {
                let (name, reservation) = read_text(&mut input, header).await?.into_parts();
                partial.row_type_array_name = Budgeted::new(Some(name), reservation);
            }
            _ => skip_unknown_field(&mut input, header, 0).await?,
        }
    }
    input.end().await?;
    partial.finish(memory)
}

#[cfg(test)]
mod tests;
