//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A singleton stores its document directly. A multi-document bucket addresses only live IDs in the transaction's ordered posting lists.

use super::{
    address, invalid, DocId, PreparedRecordWrite, Selection, VersionResult, Writer, BUCKET,
};
use uqa_storage::{mvcc::PrivatePostingLists, read_control::StorageReadControl};

#[derive(Default)]
struct Bucket {
    count: u64,
    // A document for a singleton and a posting-list identity for a larger bucket.
    member: u64,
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
            member: u64::from_be_bytes(bytes[8..].try_into().expect("member word")),
        })
    }

    fn encode(&self) -> [u8; 16] {
        let mut words = [0; 16];
        words[..8].copy_from_slice(&self.count.to_be_bytes());
        words[8..].copy_from_slice(&self.member.to_be_bytes());
        words
    }
}

impl Writer<'_> {
    pub(super) fn change_bucket(
        &mut self,
        field: &[u8],
        value: &[u8],
        id: DocId,
        adding: bool,
    ) -> VersionResult<()> {
        let key = address(BUCKET, field, value, self.control)?;
        let mut bucket = Bucket::read(self.get(&key)?.as_ref())?;
        if adding {
            if bucket.count == 1 {
                let list = self.lists.allocate()?;
                self.lists.insert(list, bucket.member, self.control)?;
                bucket.member = list;
            }
            if bucket.count == 0 {
                bucket.member = id;
            } else {
                self.lists.insert(bucket.member, id, self.control)?;
            }
            bucket.count = bucket
                .count
                .checked_add(1)
                .ok_or_else(|| invalid("private B-tree posting count overflow"))?;
        } else {
            if bucket.count >= 2 {
                let list = bucket.member;
                self.lists.remove(list, id, self.control)?;
                if bucket.count == 2 {
                    let survivor = self
                        .lists
                        .next(list, None, self.control)?
                        .ok_or_else(|| invalid("missing surviving private posting"))?;
                    self.lists.remove(list, survivor, self.control)?;
                    bucket.member = survivor;
                }
            }
            bucket.count = bucket
                .count
                .checked_sub(1)
                .ok_or_else(|| invalid("missing private B-tree posting"))?;
        }
        self.put(&key, (bucket.count != 0).then_some(&bucket.encode()[..]))
    }
}

pub(crate) struct Postings<'a> {
    current: Option<DocId>,
    lists: &'a PrivatePostingLists,
    list: u64,
    remaining: u64,
}

impl<'a> Selection<'a> {
    pub(crate) fn postings(&self, value: &[u8]) -> VersionResult<Postings<'a>> {
        let key = address(BUCKET, &self.field, value, self.control)?;
        #[cfg(test)]
        crate::btree_index::probe::private_work::SEEKS.with(|count| count.set(count.get() + 1));
        let bucket = Bucket::read(self.index.records().get(&key, self.control)?.as_ref())?;
        let mut postings = Postings {
            current: (bucket.count == 1).then_some(bucket.member),
            lists: self.index.posting_lists(),
            list: bucket.member,
            remaining: if bucket.count > 1 { bucket.count } else { 0 },
        };
        if postings.remaining != 0 {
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
        if self.remaining == 0 {
            self.current = None;
        } else {
            let next = self
                .lists
                .next(self.list, self.current, control)?
                .ok_or_else(|| invalid("incomplete private B-tree postings"))?;
            #[cfg(test)]
            crate::btree_index::probe::private_work::VISITS
                .with(|count| count.set(count.get() + 1));
            self.current = Some(next);
            self.remaining -= 1;
        }
        Ok(())
    }
}
