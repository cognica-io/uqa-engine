//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Word-aligned byte fields shared by durable SQL metadata and backup images.

pub(crate) type Word = u32;
pub(crate) const WORD_BYTES: usize = size_of::<Word>();
pub(crate) const NAME_BYTES: usize = crate::catalog::name::STORAGE_BYTES;
pub(crate) const NAME_WORDS: usize = NAME_BYTES / WORD_BYTES;
pub(crate) const ID_BYTES: usize = size_of::<[u8; 16]>();
pub(crate) const ID_WORDS: usize = ID_BYTES / WORD_BYTES;
pub(crate) fn write_bytes(bytes: &[u8], fields: &mut [Word]) {
    for (source, field) in bytes.as_chunks::<WORD_BYTES>().0.iter().zip(fields) {
        *field = Word::from_le_bytes(*source);
    }
}

pub(crate) fn read_bytes<const N: usize>(fields: &[Word]) -> [u8; N] {
    let mut bytes = [0; N];
    for (target, field) in bytes.as_chunks_mut::<WORD_BYTES>().0.iter_mut().zip(fields) {
        *target = field.to_le_bytes();
    }
    bytes
}
