//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exact typed binary batch codec.

// A spill row containing catalog tuples tags each origin. Document-only rows retain their original encoding.
const TYPED_ORIGINS: u64 = 1 << 63;
const TUPLE_IDENTIFIER_TAG: u8 = 26;
const LOG_SEQUENCE_NUMBER_TAG: u8 = 27;
const EXTENSION_TAG: u8 = 28;

mod collations;
mod decode;
mod encode;
mod extension;
mod presence;

pub(crate) use decode::{
    decode_batch, decode_constant_record, decode_document, decode_physical_row_record, BinaryReader,
};
pub(crate) use encode::{
    add_value_size, append_batches, encode_constant_record_with_control, encode_document,
    encode_physical_row_record, encode_value, encoded_batch_overhead_size, encoded_batch_size,
    encoded_borrowed_row_record_size, encoded_document_size, encoded_physical_row_record_size,
    write_raw, write_u64,
};

pub(super) const MAX_VALUE_DEPTH: usize = 128;
