//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A comparison reads two independent positions in a sealed row stream.
//! Each operand can retain its current logical block. A mutable borrow of the
//! spill prevents appends or file replacement while those blocks are visible.

use super::{ExecResult, IndexedSpill, PhysicalRow};
use std::io::{self, Read, Seek, SeekFrom};
use uqa_core::memory::{BudgetedVec, MemoryBudget, MemoryError};
use uqa_storage::temporary_file::BlockTemporaryFile;

pub(crate) struct IndexedPairs<'a> {
    source: &'a mut IndexedSpill,
    left: Window,
    right: Window,
}

impl<'a> IndexedPairs<'a> {
    pub(crate) fn new(
        source: &'a mut IndexedSpill,
        memory: &MemoryBudget,
    ) -> Result<Self, MemoryError> {
        let left = Window::for_file(&source.data, memory)?;
        let right = Window::for_file(&source.data, memory)?;
        Ok(Self {
            source,
            left,
            right,
        })
    }

    pub(crate) fn unbuffered(source: &'a mut IndexedSpill) -> Self {
        Self {
            source,
            left: Window::default(),
            right: Window::default(),
        }
    }

    pub(crate) fn release_windows(&mut self) -> bool {
        let buffered = self.left.bytes.is_some() || self.right.bytes.is_some();
        self.left = Window::default();
        self.right = Window::default();
        buffered
    }

    pub(crate) fn get(&mut self, left: u64, right: u64) -> ExecResult<(PhysicalRow, PhysicalRow)> {
        Ok((
            self.source.get_with_window(left, &mut self.left)?,
            self.source.get_with_window(right, &mut self.right)?,
        ))
    }
}

#[derive(Default)]
pub(super) struct Window {
    bytes: Option<BudgetedVec<u8>>,
    start: Option<u64>,
    #[cfg(test)]
    reads: usize,
}

impl Window {
    fn for_file<const N: usize>(
        _: &BlockTemporaryFile<N>,
        memory: &MemoryBudget,
    ) -> Result<Self, MemoryError> {
        let mut result = Self::default();
        match memory.reserve(N) {
            Ok(lease) => result.bytes = Some(BudgetedVec::from_parts(vec![0; N], lease)),
            Err(MemoryError::Limit { .. }) => (),
            Err(error) => return Err(error),
        }
        Ok(result)
    }

    pub(super) fn read_exact<const N: usize>(
        &mut self,
        file: &mut BlockTemporaryFile<N>,
        mut position: u64,
        end: u64,
        mut output: &mut [u8],
    ) -> io::Result<()> {
        let Some(block) = self.bytes.as_mut() else {
            file.seek(SeekFrom::Start(position))?;
            return file.read_exact(output);
        };
        while !output.is_empty() {
            let within = position % N as u64;
            let start = position - within;
            let valid = usize::try_from((end - start).min(N as u64)).expect("bounded block");
            if self.start != Some(start) {
                self.start = None;
                file.seek(SeekFrom::Start(start))?;
                file.read_exact(&mut block[..valid])?;
                self.start = Some(start);
                #[cfg(test)]
                {
                    self.reads += 1;
                }
            }
            let available = &block[usize::try_from(within).expect("bounded offset")..valid];
            let take = available.len().min(output.len());
            let (head, tail) = output.split_at_mut(take);
            head.copy_from_slice(&available[..take]);
            output = tail;
            position += take as u64;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PhysicalRow, RowSchema};
    use uqa_core::Value;

    #[test]
    fn repeated_comparisons_load_each_operand_block_once_and_release_the_lease() {
        let mut rows = IndexedSpill::new(RowSchema::new(vec!["k".into()])).unwrap();
        for i in 0..4 {
            rows.push(&PhysicalRow::from_values(vec![Value::Int(i)]))
                .unwrap();
        }
        let memory = MemoryBudget::new(usize::MAX);
        let mut pairs = IndexedPairs::new(&mut rows, &memory).unwrap();
        let used = memory.used();
        assert!(used > 0);
        for i in 0..32 {
            let (a, b) = pairs.get(i % 4, 3 - i % 4).unwrap();
            assert_eq!(a.value(0), Some(&Value::Int(i64::try_from(i % 4).unwrap())));
            assert_eq!(
                b.value(0),
                Some(&Value::Int(i64::try_from(3 - i % 4).unwrap()))
            );
        }
        assert_eq!((pairs.left.reads, pairs.right.reads), (1, 1));
        drop(pairs);
        assert_eq!(memory.used(), 0);
        let tight = MemoryBudget::new(used - 1);
        let mut pairs = IndexedPairs::new(&mut rows, &tight).unwrap();
        assert!(pairs.right.bytes.is_none());
        assert_eq!(pairs.get(2, 1).unwrap().1.value(0), Some(&Value::Int(1)));
    }

    #[test]
    fn long_pairs_span_blocks_and_revisit_partial_tails() {
        let mut rows = IndexedSpill::new(RowSchema::new(vec!["k".into()])).unwrap();
        let values = [
            Value::Str("a".repeat(110_000)),
            Value::Int(42),
            Value::Str("tail".into()),
        ];
        for v in &values {
            rows.push(&PhysicalRow::from_values(vec![v.clone()]))
                .unwrap();
        }
        let memory = MemoryBudget::new(usize::MAX);
        let mut pairs = IndexedPairs::new(&mut rows, &memory).unwrap();
        for (left, right) in [(1, 0), (0, 2), (2, 1)] {
            let (a, b) = pairs.get(left, right).unwrap();
            assert_eq!(a.value(0), Some(&values[usize::try_from(left).unwrap()]));
            assert_eq!(b.value(0), Some(&values[usize::try_from(right).unwrap()]));
        }
        assert!(pairs.get(3, 1).is_err());
    }
}
