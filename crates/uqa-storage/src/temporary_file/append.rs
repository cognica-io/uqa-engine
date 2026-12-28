//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Group fresh run blocks into one sequential append. Readers and replacements use the ordinary two-slot format.

use std::io::{self, IoSlice, Seek, SeekFrom, Write};
use uqa_core::io_usage::{BlockClass, BlockOperation, IOContext};

use super::{record_offset, TemporaryFile, BLOCK_BYTES, SLOT_HEADER_BYTES};

const BLOCKS: usize = 32;
static EMPTY_SLOT: [u8; SLOT_HEADER_BYTES + BLOCK_BYTES] = [0; SLOT_HEADER_BYTES + BLOCK_BYTES];

impl TemporaryFile {
    pub(crate) const BLOCK_BYTES: usize = BLOCK_BYTES;
    pub(crate) const RUN_BUFFER_BYTES: usize = BLOCKS * BLOCK_BYTES;

    /// Consume an expendable spill buffer in place. Only complete new blocks
    /// share a write. Overwrites and partial tails keep slot-by-slot publication.
    pub(crate) fn write_run_buffer(&mut self, bytes: &mut [u8]) -> io::Result<()> {
        let count = (bytes.len() / BLOCK_BYTES).min(BLOCKS);
        if count < 2 || !self.position.is_multiple_of(BLOCK_BYTES as u64) {
            return self.write_all(bytes);
        }
        let mut owner = self.owner.lock();
        if self.position != owner.length || owner.unpublished_tail {
            drop(owner);
            return self.write_all(bytes);
        }
        let (full, tail) = bytes.split_at_mut(count * BLOCK_BYTES);
        let original = self.position;
        let start = original / BLOCK_BYTES as u64;
        let end = record_offset::<BLOCK_BYTES>(start + count as u64)?;
        let mut headers = [[0; 1 + SLOT_HEADER_BYTES]; BLOCKS];
        for (index, block) in full.chunks_exact_mut(BLOCK_BYTES).enumerate() {
            headers[index][1..].copy_from_slice(&owner.seal_block(start + index as u64, block)?);
        }

        // Include the inactive slots as shared zero padding. This trades
        // sparse holes for a single file extension across consecutive blocks.
        let mut pieces = [IoSlice::new(&[]); BLOCKS * 3];
        for (index, block) in full.chunks_exact(BLOCK_BYTES).enumerate() {
            pieces[index * 3] = IoSlice::new(&headers[index]);
            pieces[index * 3 + 1] = IoSlice::new(block);
            pieces[index * 3 + 2] = IoSlice::new(&EMPTY_SLOT);
        }
        let observation =
            IOContext::block_operation(BlockClass::Temporary, BlockOperation::Write, count as u64);
        owner
            .file
            .as_file_mut()
            .seek(SeekFrom::Start(record_offset::<BLOCK_BYTES>(start)?))?;
        if let Some(space) = &mut owner.space {
            space.resize(end)?;
        }
        if let Err(error) = owner.write_physical_vectored(&mut pieces[..count * 3]) {
            owner.rollback_length(original, &error)?;
            return Err(error);
        }
        owner.length += full.len() as u64;
        self.position = owner.length;
        drop(owner);
        if let Some(observation) = observation {
            observation.complete();
        }
        self.write_all(tail)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::super::RECORD_BYTES;
    use super::*;

    #[test]
    fn combined_append_preserves_framing_partial_tails_and_replacements() {
        let mut file = TemporaryFile::new().unwrap();
        let mut expected: Vec<u8> = (0..TemporaryFile::RUN_BUFFER_BYTES + 7)
            .map(|index| (index % 251) as u8)
            .collect();
        file.write_run_buffer(&mut expected.clone()).unwrap();
        assert_eq!(file.owner.lock().faults.write_requests, 3);
        assert_eq!(
            std::fs::metadata(file.path()).unwrap().len(),
            TemporaryFile::physical_len_for(expected.len() as u64).unwrap()
        );
        let mut actual = Vec::new();
        file.reopen().unwrap().read_to_end(&mut actual).unwrap();
        assert_eq!(actual, expected);
        file.seek(SeekFrom::Start(BLOCK_BYTES as u64 - 1)).unwrap();
        file.write_all(b"xy").unwrap();
        expected[BLOCK_BYTES - 1..=BLOCK_BYTES].copy_from_slice(b"xy");
        actual.clear();
        file.reopen().unwrap().read_to_end(&mut actual).unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn failed_combined_append_publishes_no_prefix_and_can_retry() {
        let mut file = TemporaryFile::new().unwrap();
        let prefix = vec![42; BLOCK_BYTES];
        file.write_all(&prefix).unwrap();
        let mut reader = file.reopen().unwrap();
        file.fail_write_after(RECORD_BYTES + SLOT_HEADER_BYTES + 2);
        assert!(file
            .write_run_buffer(&mut vec![55; 3 * BLOCK_BYTES])
            .is_err());
        assert_eq!(file.stream_position().unwrap(), prefix.len() as u64);
        let mut actual = Vec::new();
        reader.read_to_end(&mut actual).unwrap();
        assert_eq!(actual, prefix);
        file.write_run_buffer(&mut vec![99; 3 * BLOCK_BYTES])
            .unwrap();
        actual.clear();
        file.reopen().unwrap().read_to_end(&mut actual).unwrap();
        assert_eq!(&actual[..BLOCK_BYTES], &prefix);
        assert!(actual[BLOCK_BYTES..].iter().all(|byte| *byte == 99));
    }
}
