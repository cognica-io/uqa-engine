//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Direct seeks of a value and of the values of an interval over the latest projection, with private replacements reconciled before publication.

use super::super::private_btree::{Postings, Selection};
use super::{Family, NativeRecordIdentity, NativeRecordOwner, NativeSnapshot, PrivateRows};
use crate::{
    btree_index::{decode_value, probe::IndexProbe},
    connection::Result,
    SQLiteError,
};
use rusqlite::types::ValueRef;
use uqa_core::{memory::BudgetedVec, DocId};

impl NativeSnapshot {
    pub(crate) fn probe_index(
        &self,
        table: &str,
        owner: NativeRecordOwner,
        field: ValueRef<'_>,
        probe: &IndexProbe,
    ) -> Result<Option<Vec<DocId>>> {
        let mut ids = BudgetedVec::new(self.control.memory());
        let mut failure = None;
        let supported = self.visit_index(table, owner, field, probe, &mut |id| {
            if let Err(error) = ids.push(id) {
                failure = Some(error);
                false
            } else {
                true
            }
        })?;
        if let Some(error) = failure {
            // The provider's seek holds an interval while its postings are merged with the session's changes into this result. One that does not fit beside itself is declined as one that does not fit at all, and the caller answers without the index.
            if probe.is_interval() {
                return Ok(None);
            }
            return Err(error.into());
        }
        Ok(supported.then(|| crate::btree_index::probe::into_ids(ids)))
    }

    /// Merge the physical hits of a probe, in document order, with private replacements without collecting either population. A declined probe never invokes `visit`.
    pub(crate) fn visit_index(
        &self,
        table: &str,
        owner: NativeRecordOwner,
        field: ValueRef<'_>,
        probe: &IndexProbe,
        visit: &mut dyn FnMut(DocId) -> bool,
    ) -> Result<bool> {
        let control = &self.control;
        control.check()?;
        let private = self.view.private_revision().is_some();
        let indexed = self
            .view
            .private_record_index()
            .zip(probe.equality_key())
            .map(|(index, key)| {
                Selection::new(index, owner, field, control).map(|selection| (selection, key))
            })
            .transpose()?;
        if let Some((selection, _)) = &indexed {
            if !selection.complete(owner)? {
                return Ok(false);
            }
        } else if private
            && (!self.private_index_support_complete(owner, field)?
                || !self.private_values_supported(owner, field, probe)?)
        {
            return Ok(false);
        }
        let entries = NativeRecordIdentity::new(Family::BtreeIndexEntries, owner)?;
        let visited =
            self.read_table_projection(table, owner, control, &mut |connection, table| {
                let mut rows;
                let mut private = match &indexed {
                    Some((selection, key)) => PrivateCandidates::Indexed(selection.postings(key)?),
                    None if private => {
                        rows = PrivateRows::after(&self.view, entries, &[field], None, control)?;
                        PrivateCandidates::Rows(&mut rows)
                    }
                    None => PrivateCandidates::Empty,
                };
                let mut stopped = false;
                let supported = probe.visit(connection, table, field, control, &mut |id| {
                    let mut replaced = false;
                    while let Some(next) = private.peek()? {
                        if next > id {
                            break;
                        }
                        replaced |= next == id;
                        if !private.deliver(probe, control, visit)? {
                            stopped = true;
                            return Ok(false);
                        }
                    }
                    if !replaced {
                        if let Some((selection, _)) = &indexed {
                            replaced = selection.masks(id)?;
                        }
                        if !replaced && !visit(id) {
                            stopped = true;
                        }
                    }
                    Ok(!stopped)
                })?;
                if supported && !stopped {
                    while private.peek()?.is_some() && private.deliver(probe, control, visit)? {}
                }
                Ok(Some(supported))
            })?;
        Ok(visited == Some(true))
    }

    /// Validate private comparison domains before the first candidate is delivered. The second sequential pass merges their keys without a resident mask.
    fn private_values_supported(
        &self,
        owner: NativeRecordOwner,
        field: ValueRef<'_>,
        probe: &IndexProbe,
    ) -> Result<bool> {
        let mut rows = PrivateRows::after(
            &self.view,
            NativeRecordIdentity::new(Family::BtreeIndexEntries, owner)?,
            &[field],
            None,
            &self.control,
        )?;
        while rows.peek().is_some() {
            if rows.visit(&mut |row| probe.answers(&private_value(row)?, &self.control))?
                == Some(false)
            {
                return Ok(false);
            }
            rows.advance()?;
        }
        Ok(true)
    }

    /// Check only changed identities. The committed population certificate supplies completeness for every unchanged identity; metadata probes avoid decoding document bodies.
    fn private_index_support_complete(
        &self,
        owner: NativeRecordOwner,
        field: ValueRef<'_>,
    ) -> Result<bool> {
        for (source, target) in [
            (Family::Documents, Family::BtreeIndexEntries),
            (Family::BtreeIndexEntries, Family::Documents),
        ] {
            let prefix = [field];
            let prefix = if source == Family::Documents {
                &[][..]
            } else {
                &prefix[..]
            };
            let mut rows = PrivateRows::after(
                &self.view,
                NativeRecordIdentity::new(source, owner)?,
                prefix,
                None,
                &self.control,
            )?;
            while let Some(id) = rows.peek() {
                let key = [field, ValueRef::Integer(id)];
                let key = if target == Family::Documents {
                    &key[1..]
                } else {
                    &key[..]
                };
                #[cfg(test)]
                crate::btree_index::probe::private_work::COUNTERPARTS
                    .set(crate::btree_index::probe::private_work::COUNTERPARTS.get() + 1);
                if rows.live()? != self.contains_row(target, owner, key)? {
                    return Ok(false);
                }
                rows.advance()?;
            }
        }
        Ok(true)
    }
}

fn private_value(row: &[ValueRef<'_>]) -> Result<uqa_core::Value> {
    #[cfg(test)]
    crate::btree_index::probe::private_work::DECODES
        .set(crate::btree_index::probe::private_work::DECODES.get() + 1);
    let value = row[3]
        .as_str()
        .map_err(|_| SQLiteError::StorageBackend("native B-tree value must be text".into()))?;
    decode_value(value)
}

fn visit_private(
    private: &mut PrivateRows<'_>,
    probe: &IndexProbe,
    control: &uqa_storage::read_control::StorageReadControl,
    visit: &mut dyn FnMut(DocId) -> bool,
) -> Result<bool> {
    let id = crate::btree_index::decode_doc_id(private.peek().expect("selected private identity"))?;
    let more = private.visit(
        &mut |row| match probe.matches(&private_value(row)?, control)? {
            Some(true) => Ok(visit(id)),
            Some(false) => Ok(true),
            None => Err(SQLiteError::StorageBackend(
                "validated private index comparison changed".into(),
            )),
        },
    )?;
    private.advance()?;
    Ok(more != Some(false))
}

enum PrivateCandidates<'cursor, 'snapshot> {
    Empty,
    Indexed(Postings<'snapshot>),
    Rows(&'cursor mut PrivateRows<'snapshot>),
}

impl PrivateCandidates<'_, '_> {
    fn peek(&self) -> Result<Option<DocId>> {
        match self {
            Self::Empty => Ok(None),
            Self::Indexed(hits) => Ok(hits.peek()),
            Self::Rows(rows) => rows
                .peek()
                .map(crate::btree_index::decode_doc_id)
                .transpose(),
        }
    }

    fn deliver(
        &mut self,
        probe: &IndexProbe,
        control: &uqa_storage::read_control::StorageReadControl,
        visit: &mut dyn FnMut(DocId) -> bool,
    ) -> Result<bool> {
        match self {
            Self::Empty => unreachable!("selected private candidate"),
            Self::Indexed(hits) => {
                control.check()?;
                let more = visit(hits.peek().expect("selected private posting"));
                if more {
                    hits.advance(control)?;
                }
                Ok(more)
            }
            Self::Rows(rows) => visit_private(rows, probe, control, visit),
        }
    }
}
