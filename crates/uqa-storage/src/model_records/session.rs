//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One session supplies the committed and private parts of every model operation.
//! Only host code may visit borrowed records while a provider gate is held.

use super::{ModelNamespace, ModelRecordKey, ModelSection};
use crate::{
    key_value::KeyValueRead,
    mvcc::{SerializableReadContext, VersionError, VersionResult},
    read_control::{KeyValueWhileVisitor, StorageReadControl},
    KeyValueBatch, KeyValueStorageBackend, PersistentStorageBackend, StorageBackendResult,
};
use std::{
    num::NonZeroU32,
    ops::{Bound, Deref},
};
use uqa_core::memory::BudgetedVec;

mod read;
mod write;

pub enum Encoded<'a> {
    Direct(&'a [u8]),
    Framed(BudgetedVec<u8>),
}
impl Deref for Encoded<'_> {
    type Target = [u8];
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Direct(bytes) => bytes,
            Self::Framed(bytes) => bytes,
        }
    }
}

#[derive(Clone, Copy)]
pub enum AddressForm {
    Key,
    Prefix,
}

/// The physical codec has no authority over section choice, read bounds, or mutation semantics.
pub trait ModelLayout {
    fn address<'a>(
        &self,
        bytes: &'a [u8],
        form: AddressForm,
        control: &StorageReadControl,
    ) -> VersionResult<Encoded<'a>>;
    fn decode<'a>(
        &self,
        key: &'a [u8],
        row: &'a [u8],
        control: &StorageReadControl,
    ) -> VersionResult<(&'a [u8], &'a [u8])>;
    fn encode<'a>(
        &self,
        address: &[u8],
        payload: &'a [u8],
        control: &StorageReadControl,
    ) -> VersionResult<Encoded<'a>>;
}
impl ModelLayout for ModelRecordKey {
    fn address<'a>(
        &self,
        bytes: &'a [u8],
        _: AddressForm,
        _: &StorageReadControl,
    ) -> VersionResult<Encoded<'a>> {
        Ok(Encoded::Direct(bytes))
    }
    fn decode<'a>(
        &self,
        key: &'a [u8],
        row: &'a [u8],
        _: &StorageReadControl,
    ) -> VersionResult<(&'a [u8], &'a [u8])> {
        Ok((key, row))
    }
    fn encode<'a>(
        &self,
        _: &[u8],
        payload: &'a [u8],
        _: &StorageReadControl,
    ) -> VersionResult<Encoded<'a>> {
        Ok(Encoded::Direct(payload))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ModelRead<'a> {
    pub section: ModelSection,
    pub start: Bound<&'a [u8]>,
    pub end: Bound<&'a [u8]>,
    pub limit: NonZeroU32,
}

#[derive(Clone, Copy, Debug)]
pub enum ModelEdit<'a> {
    Replace {
        expected: Option<&'a [u8]>,
        replacement: Option<&'a [u8]>,
    },
    Add(i64),
}
#[derive(Clone, Copy, Debug)]
pub struct ModelChange<'a> {
    pub section: NonZeroU32,
    pub key: &'a [u8],
    pub edit: ModelEdit<'a>,
}

#[derive(Clone, Copy, Debug)]
pub enum ModelWrite<'a> {
    Stage(&'a [ModelChange<'a>]),
    Retire,
}

/// A storage session implementing the model record protocol. Providers must stage
/// atomically in the active transaction. A write cannot begin its own transaction.
pub trait ModelStore: Send + Sync {
    fn visit(
        &self,
        read: ModelRead<'_>,
        control: &StorageReadControl,
        visit: &mut KeyValueWhileVisitor<'_>,
    ) -> StorageBackendResult<()>;
    fn apply(
        &self,
        namespace: ModelNamespace,
        write: ModelWrite<'_>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()>;
}

pub struct ModelView<'a> {
    pub layout: &'a dyn ModelLayout,
    pub reader: &'a dyn KeyValueRead,
    pub control: &'a StorageReadControl,
}

pub fn read_context(
    session: &dyn PersistentStorageBackend,
) -> StorageBackendResult<Option<SerializableReadContext>> {
    session
        .serializable_session()
        .map(crate::mvcc::SerializableSession::serializable_read_context)
        .transpose()
        .map(Option::flatten)
}

pub fn require_transaction(staged: bool) -> StorageBackendResult<()> {
    if staged {
        Ok(())
    } else {
        Err(VersionError::TransactionFinished.into_storage_error())
    }
}

impl ModelStore for KeyValueStorageBackend {
    fn visit(
        &self,
        read: ModelRead<'_>,
        control: &StorageReadControl,
        visit: &mut KeyValueWhileVisitor<'_>,
    ) -> StorageBackendResult<()> {
        let context = read_context(self)?;
        self.store().with_read_view(&mut |reader| {
            ModelView {
                layout: &ModelRecordKey,
                reader,
                control,
            }
            .visit(read, context.as_ref(), visit)
            .map_err(VersionError::into_storage_error)
        })
    }
    fn apply(
        &self,
        namespace: ModelNamespace,
        write: ModelWrite<'_>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        let staged = self
            .store()
            .try_with_transaction_mutation(&mut |reader, batch| {
                ModelView {
                    layout: &ModelRecordKey,
                    reader,
                    control,
                }
                .apply(namespace, write, batch)
                .map_err(VersionError::into_storage_error)
            })?;
        require_transaction(staged)
    }
}
