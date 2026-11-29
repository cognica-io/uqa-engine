//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A singleton bucket stores its document directly. Multiple equal private values use document-ordered keys in the same spillable root; the count and XOR recover the sole remaining identity after any removal.

use super::{
    address, invalid, DocId, PreparedRecordWrite, Selection, VersionResult, Writer, BUCKET,
    POSTINGS,
};
use uqa_storage::{mvcc::PrivateRecordCursor, read_control::StorageReadControl};

#[derive(Default)]
struct Bucket {
    count: u64,
    ids: u64,
}

impl Bucket {
    fn read(record: Option<&PreparedRecordWrite>) -> VersionResult<Self> {
        let Some(bytes) = record.and_then(PreparedRecordWrite::value) else {
            return Ok(Self::default());
        };
        let bytes: &[u8; 16] = bytes
            .try_into()
            .map_err(|_| invalid("invalid private B-tree postings"))?;
        Ok(Self {
            count: u64::from_be_bytes(bytes[..8].try_into().expect("count word")),
            ids: u64::from_be_bytes(bytes[8..].try_into().expect("identity word")),
        })
    }

    fn encode(&self) -> [u8; 16] {
        let mut words = [0; 16];
        words[..8].copy_from_slice(&self.count.to_be_bytes());
        words[8..].copy_from_slice(&self.ids.to_be_bytes());
        words
    }
}

impl Writer<'_> {
    pub(super) fn change_bucket(
        &self,
        field: &[u8],
        value: &[u8],
        id: DocId,
        adding: bool,
    ) -> VersionResult<()> {
        let key = address(BUCKET, field, value, self.control)?;
        let mut bucket = Bucket::read(self.get(&key)?.as_ref())?;
        let posting = |id: DocId| address(POSTINGS, &key, &id.to_be_bytes(), self.control);
        if adding {
            if bucket.count == 1 {
                self.put(&posting(bucket.ids)?, Some(&[]))?;
            }
            if bucket.count >= 1 {
                self.put(&posting(id)?, Some(&[]))?;
            }
            bucket.count = bucket
                .count
                .checked_add(1)
                .ok_or_else(|| invalid("private B-tree posting count overflow"))?;
        } else {
            if bucket.count >= 2 {
                self.put(&posting(id)?, None)?;
                if bucket.count == 2 {
                    // The surviving identity moves back into the singleton header.
                    self.put(&posting(bucket.ids ^ id)?, None)?;
                }
            }
            bucket.count = bucket
                .count
                .checked_sub(1)
                .ok_or_else(|| invalid("missing private B-tree posting"))?;
        }
        bucket.ids ^= id;
        self.put(&key, (bucket.count != 0).then_some(&bucket.encode()[..]))
    }
}

pub(crate) struct Postings<'a> {
    current: Option<DocId>,
    cursor: Option<PrivateRecordCursor<'a>>,
    remaining: u64,
}

impl<'a> Selection<'a> {
    pub(crate) fn postings(&self, value: &[u8]) -> VersionResult<Postings<'a>> {
        let key = address(BUCKET, &self.field, value, self.control)?;
        #[cfg(test)]
        crate::btree_index::probe::private_work::SEEKS.with(|count| count.set(count.get() + 1));
        let bucket = Bucket::read(self.index.get(&key, self.control)?.as_ref())?;
        let mut postings = Postings {
            current: (bucket.count == 1).then_some(bucket.ids),
            cursor: None,
            remaining: 0,
        };
        if bucket.count > 1 {
            let prefix = address(POSTINGS, &key, &[], self.control)?;
            postings.cursor = Some(self.index.cursor(&prefix, None, self.control)?);
            postings.remaining = bucket.count;
            postings.advance(self.control)?;
        }
        Ok(postings)
    }
}

impl Postings<'_> {
    pub(crate) fn peek(&self) -> Option<DocId> {
        self.current
    }

    pub(crate) fn advance(&mut self, control: &StorageReadControl) -> VersionResult<()> {
        self.current = None;
        if self.remaining > 0 {
            let cursor = self.cursor.as_mut().expect("multi-document bucket");
            while let Some(entry) = cursor.next(control)? {
                #[cfg(test)]
                crate::btree_index::probe::private_work::VISITS
                    .with(|count| count.set(count.get() + 1));
                if entry.metadata().live {
                    let key = entry.key();
                    self.current = Some(u64::from_be_bytes(
                        key[key.len() - 8..].try_into().expect("document suffix"),
                    ));
                    self.remaining -= 1;
                    return Ok(());
                }
            }
            return Err(invalid("incomplete private B-tree postings"));
        }
        Ok(())
    }
}
