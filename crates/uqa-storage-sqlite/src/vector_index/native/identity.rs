//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retained vector generations distinguish committed data and non-reusable private changes.

use super::NativeVectorRead;
use crate::mvcc::native::{
    NativeRecordFamily as Family, NativeRecordIdentity, NativeRecordOwner, NativeSnapshot,
};
use crate::Result;
use rusqlite::types::ValueRef;
use uqa_storage::mvcc::{CommitSequence, PrivateRecordRevision};

#[derive(Clone, PartialEq, Eq)]
pub(in crate::vector_index) struct VectorIdentity {
    owner: NativeRecordOwner,
    committed: Option<CommitSequence>,
    private: Option<PrivateRecordRevision>,
}

impl VectorIdentity {
    pub(in crate::vector_index) fn owner(&self) -> NativeRecordOwner {
        self.owner
    }

    pub(in crate::vector_index) fn is_private(&self) -> bool {
        self.private.is_some()
    }

    /// The provider must prove that this exact staged view committed without an intervening logical change or later session mutation.
    pub(in crate::vector_index) fn after_uncontended_commit(
        mut self,
        sequence: CommitSequence,
    ) -> Self {
        self.committed = Some(sequence);
        self.private = None;
        self
    }
}

pub(in crate::vector_index) fn identity(
    read: &NativeVectorRead<'_>,
    families: &[Family],
) -> Result<Option<VectorIdentity>> {
    identity_for(
        read.snapshot,
        read.owner,
        &read.index.table,
        &read.index.field,
        families,
    )
}

pub(in crate::vector_index) fn identity_for(
    snapshot: &NativeSnapshot,
    owner: Option<NativeRecordOwner>,
    table: &str,
    field: &str,
    families: &[Family],
) -> Result<Option<VectorIdentity>> {
    let Some(owner) = owner else {
        return Ok(None);
    };
    let key = snapshot.data_revision_key(table, &snapshot.control)?;
    let committed = snapshot
        .view
        .committed()
        .metadata(&key, &snapshot.control)?
        .and_then(|meta| meta.revision);
    let mut private = None;
    for &family in families {
        let prefix = NativeRecordIdentity::new(family, owner)?
            .encode_prefix(&[ValueRef::Text(field.as_bytes())], &snapshot.control)?;
        private = private.max(
            snapshot
                .view
                .private_scope_revision(&prefix, &snapshot.control)?,
        );
    }
    Ok(Some(VectorIdentity {
        owner,
        committed,
        private,
    }))
}
