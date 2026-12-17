//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stable physical identities and immutable extension payloads. Selection of
//! codecs, SQL operations and their execution belongs to the caller.

use crate::{
    catalog_identity::DatabaseId,
    image_io::{AsyncImageInput, ImageDecoder, ImageIoError, ImageOutput},
    memory::{Budgeted, BudgetedVec, MemoryBudget, MemoryError},
    CancellationToken, QueryCancelled,
};
use std::{
    cmp::Ordering,
    hash::{Hash, Hasher},
    num::NonZeroU32,
    sync::Arc,
};

/// An installation is identified by the storage incarnation and the
/// non-reused object identity allocated when the type was created.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ExtensionTypeIdentity {
    database: DatabaseId,
    object: [u8; 16],
}

impl ExtensionTypeIdentity {
    pub fn new(database: DatabaseId, object: [u8; 16]) -> Result<Self, EnvelopeError> {
        if database.as_bytes() == [0; 16] || object == [0; 16] {
            return Err(EnvelopeError::InvalidIdentity);
        }
        Ok(Self { database, object })
    }

    pub const fn database(self) -> DatabaseId {
        self.database
    }
    pub const fn object(self) -> [u8; 16] {
        self.object
    }
}

/// A format number is scoped to the installed type. Its meaning is fixed
/// across releases that declare it readable.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct StorageIdentity {
    pub ty: ExtensionTypeIdentity,
    pub format: NonZeroU32,
}

/// A reader must select a compatible codec and bound the payload before
/// allocating the body of a frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StorageLayout {
    pub identity: StorageIdentity,
    pub maximum_bytes: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum EnvelopeError {
    #[error("unsupported extension value frame")]
    UnsupportedFrame,
    #[error("invalid extension type identity")]
    InvalidIdentity,
    #[error("extension value belongs to a different database or type")]
    DifferentType,
    #[error("unrecognized extension storage format {0}")]
    UnsupportedFormat(u32),
    #[error("extension value exceeds the storage format limit of {0} bytes")]
    PayloadTooLarge(usize),
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Cancelled(#[from] QueryCancelled),
    #[error(transparent)]
    Image(#[from] ImageIoError),
}

impl StorageLayout {
    pub fn check_identity(self, identity: StorageIdentity) -> Result<(), EnvelopeError> {
        if identity.ty != self.identity.ty {
            return Err(EnvelopeError::DifferentType);
        }
        if identity.format != self.identity.format {
            return Err(EnvelopeError::UnsupportedFormat(identity.format.get()));
        }
        Ok(())
    }

    pub fn check_length(self, length: usize) -> Result<(), EnvelopeError> {
        if length > self.maximum_bytes {
            return Err(EnvelopeError::PayloadTooLarge(self.maximum_bytes));
        }
        Ok(())
    }
}

/// Input that has passed framing, identity and size checks. Domain validation
/// must succeed before it can become an extension value.
#[derive(Debug)]
pub struct ExtensionFrame {
    identity: StorageIdentity,
    payload: Budgeted<Vec<u8>>,
}

const MAGIC: &[u8; 8] = b"UQAXV001";

impl ExtensionFrame {
    /// Transfer an encoder's existing allocation and reservation.
    pub fn encoded(layout: StorageLayout, payload: BudgetedVec<u8>) -> Result<Self, EnvelopeError> {
        layout.check_length(payload.len())?;
        let (bytes, charge) = payload.into_parts();
        Ok(Self {
            identity: layout.identity,
            payload: Budgeted::new(bytes, charge),
        })
    }

    /// Read one frame from the enclosing continuation. Only the fixed header
    /// is consumed if the selected type or storage format is incompatible.
    pub async fn read_from(
        input: &mut AsyncImageInput<'_>,
        layout: StorageLayout,
    ) -> Result<Self, EnvelopeError> {
        Self::read_selected(input, |_| Ok(layout)).await
    }

    /// Resolve a readable format from the fixed header before requesting
    /// the payload length or allocating the body. Selection cannot change
    /// the type or format recorded by the writer.
    pub async fn read_selected(
        input: &mut AsyncImageInput<'_>,
        select: impl FnOnce(StorageIdentity) -> Result<StorageLayout, EnvelopeError>,
    ) -> Result<Self, EnvelopeError> {
        if input.array().await? != *MAGIC {
            return Err(EnvelopeError::UnsupportedFrame);
        }
        let database = DatabaseId::from_bytes(input.array().await?);
        let ty = ExtensionTypeIdentity::new(database, input.array().await?)?;
        let number = u32::from_le_bytes(input.array().await?);
        let format = NonZeroU32::new(number).ok_or(EnvelopeError::UnsupportedFormat(number))?;
        let identity = StorageIdentity { ty, format };
        let layout = select(identity)?;
        layout.check_identity(identity)?;
        let length = input.count().await?;
        layout.check_length(length)?;
        let payload = input.payload(length).await?;
        Ok(Self { identity, payload })
    }

    pub fn decoder(
        layout: StorageLayout,
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<ImageDecoder<Self, EnvelopeError>, EnvelopeError> {
        Ok(ImageDecoder::new(
            memory,
            cancellation,
            move |mut reader| async move { Self::read_from(&mut reader.input(), layout).await },
        )?)
    }

    pub fn identity(&self) -> StorageIdentity {
        self.identity
    }
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// The caller supplies the selected domain validator. Its error is
    /// preserved. Cancellation during the callback prevents publication.
    pub fn validate<E: From<EnvelopeError>>(
        self,
        cancellation: &CancellationToken,
        validate: impl FnOnce(StorageIdentity, &[u8]) -> Result<(), E>,
    ) -> Result<ExtensionValue, E> {
        cancellation.check().map_err(EnvelopeError::from)?;
        validate(self.identity, self.payload())?;
        cancellation.check().map_err(EnvelopeError::from)?;
        let Self { identity, payload } = self;
        let (bytes, memory) = payload.into_parts();
        let payload = Budgeted::new(Payload { identity, bytes }, memory)
            .into_shared()
            .map_err(EnvelopeError::from)?;
        Ok(ExtensionValue(payload))
    }
}

struct Payload {
    identity: StorageIdentity,
    bytes: Vec<u8>,
}

/// An immutable, validated value. Clones share the bytes and their memory
/// charge. Only representation-level operations are available in Core.
#[derive(Clone)]
pub struct ExtensionValue(Arc<Budgeted<Payload>>);

impl ExtensionValue {
    pub fn identity(&self) -> StorageIdentity {
        self.0.identity
    }
    pub fn payload(&self) -> &[u8] {
        &self.0.bytes
    }
    pub fn reserved_bytes(&self) -> usize {
        self.0.reserved_bytes()
    }
}

impl StorageIdentity {
    /// Visit the canonical frame without a second payload allocation.
    /// Size accounting and byte sinks see the identical fragments.
    pub fn frame_parts<T>(
        self,
        payload: &[u8],
        visit: impl FnOnce(&[&[u8]]) -> T,
    ) -> Result<T, EnvelopeError> {
        let length = u64::try_from(payload.len()).map_err(|_| MemoryError::SizeOverflow)?;
        Ok(visit(&[
            MAGIC,
            &self.ty.database().as_bytes(),
            &self.ty.object(),
            &self.format.get().to_le_bytes(),
            &length.to_le_bytes(),
            payload,
        ]))
    }
}

impl ExtensionValue {
    /// Write the same representation for storage and spill. Host type input
    /// and output functions own their wire encoding separately.
    pub fn write_frame(&self, output: &mut ImageOutput<'_>) -> Result<(), EnvelopeError> {
        self.identity().frame_parts(self.payload(), |parts| {
            parts.iter().try_for_each(|part| output.bytes(part))
        })??;
        Ok(())
    }

    /// Internal bookkeeping only. Binding an SQL comparison requires its own
    /// operator and may fail even when both payloads are valid.
    pub fn representation_cmp(&self, other: &Self) -> Ordering {
        self.identity()
            .cmp(&other.identity())
            .then_with(|| self.payload().cmp(other.payload()))
    }
    pub fn hash_representation<H: Hasher>(&self, state: &mut H) {
        self.identity().hash(state);
        self.payload().hash(state);
    }
}

impl crate::memory::ObserveAllocations for ExtensionValue {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut crate::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), crate::ValueRetentionError> {
        if observer.shared_owner(self.0.as_ref())? {
            let owner = size_of::<Budgeted<Payload>>();
            observer.allocation(owner, owner)?;
            observer.buffer::<u8>(self.0.bytes.len(), self.0.bytes.capacity())?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for ExtensionValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionValue")
            .field("identity", &self.identity())
            .field("length", &self.payload().len())
            .finish()
    }
}

mod tuple;

#[cfg(test)]
mod tests;
