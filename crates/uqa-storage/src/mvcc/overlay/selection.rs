//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Requested identities reuse ordered readers without scanning gaps between sparse keys.

use std::ops::Bound;

use uqa_core::memory::BudgetedVec;

use super::{PrivateRecordSnapshot, TieredChange, TieredCursor};
use crate::mvcc::{PreparedRecordWrite, RecordMetadata, VersionResult};
use crate::read_control::StorageReadControl;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Position {
    Unstarted,
    Point,
    Ordered,
    Failed,
}

pub(in crate::mvcc) struct PrivateRecordSelection<'a> {
    snapshot: &'a PrivateRecordSnapshot,
    cursor: Option<TieredCursor<'a>>,
    current: Option<TieredChange<'a>>,
    last: BudgetedVec<u8>,
    position: Position,
}

impl<'a> PrivateRecordSelection<'a> {
    pub(in crate::mvcc) fn new(
        snapshot: &'a PrivateRecordSnapshot,
        control: &StorageReadControl,
    ) -> Self {
        Self {
            snapshot,
            cursor: None,
            current: None,
            last: BudgetedVec::new(control.memory()),
            position: Position::Unstarted,
        }
    }

    pub(in crate::mvcc) fn metadata(
        &mut self,
        key: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<Option<RecordMetadata>> {
        Ok(self
            .select(key, control, false)?
            .map(TieredChange::metadata))
    }

    pub(in crate::mvcc) fn read(
        &mut self,
        key: &[u8],
        control: &StorageReadControl,
        single_key: bool,
    ) -> VersionResult<Option<PreparedRecordWrite>> {
        self.select(key, control, single_key)?
            .map(|change| change.write(control))
            .transpose()
    }

    fn select(
        &mut self,
        key: &[u8],
        control: &StorageReadControl,
        single_key: bool,
    ) -> VersionResult<Option<&TieredChange<'a>>> {
        if self.position == Position::Failed {
            return Err(crate::StorageBackendError::Other(
                "private record selection cannot resume after an error".into(),
            )
            .into());
        }
        if let Err(error) = self.advance(key, control, single_key) {
            self.cursor = None;
            self.current = None;
            self.position = Position::Failed;
            return Err(error);
        }
        Ok(self.current.as_ref().filter(|change| change.key() == key))
    }

    fn advance(
        &mut self,
        key: &[u8],
        control: &StorageReadControl,
        single_key: bool,
    ) -> VersionResult<()> {
        control.check()?;
        if self.snapshot.revision.is_none() {
            return Ok(());
        }
        if self.position == Position::Point && key == &*self.last {
            return Ok(());
        }
        if self.position == Position::Unstarted && single_key {
            // A first singleton needs only the newest change for this key. Open ordered readers if a subsequent request asks for a different key.
            self.current =
                super::tiers::lookup(&self.snapshot.records, &self.snapshot.runs, key, control)?;
            self.position = Position::Point;
        } else if self.position != Position::Ordered || key < &*self.last {
            // Release readers before resetting so a backwards request cannot retain two sets of decoded blocks.
            self.current = None;
            self.cursor = None;
            let mut cursor = TieredCursor::new(
                Some(&self.snapshot.records),
                &self.snapshot.runs,
                Bound::Included(key),
                control,
            )?;
            self.current = cursor.next(control)?;
            self.cursor = Some(cursor);
            self.position = Position::Ordered;
        } else if self
            .current
            .as_ref()
            .is_some_and(|change| change.key() < key)
        {
            self.current = None;
            self.current = self
                .cursor
                .as_mut()
                .expect("started selection")
                .seek_to(key, control)?;
        }
        if self.current.is_none() {
            self.cursor = None;
        }
        self.last.clear();
        self.last.extend_from_slice(key)?;
        Ok(())
    }
}
