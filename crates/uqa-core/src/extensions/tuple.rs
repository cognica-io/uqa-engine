//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A physical tuple already supplies its database and field length. Keep
//! the type incarnation and format in the field, including across restore.
//! Standalone frames retain their explicit database and size.

use super::{EnvelopeError, ExtensionFrame, ExtensionTypeIdentity, ExtensionValue, StorageLayout};
use crate::{
    memory::{BudgetedVec, MemoryBudget},
    CancellationToken,
};
use std::num::NonZeroU32;

const TAG: &[u8; 8] = b"UQAXD001";

impl ExtensionValue {
    /// The tuple encoder writes these fragments to its existing field buffer.
    pub fn tuple_parts<T>(&self, write: impl FnOnce(&[&[u8]]) -> T) -> T {
        let identity = self.identity();
        write(&[
            TAG,
            &identity.ty.object(),
            &identity.format.get().to_le_bytes(),
            self.payload(),
        ])
    }
}

impl ExtensionFrame {
    /// Only the containing relation supplies the database. Resolve the
    /// installed type and check the declared bound before copying any body.
    pub fn from_tuple(
        field: &[u8],
        ty: ExtensionTypeIdentity,
        select: impl FnOnce(NonZeroU32) -> Result<StorageLayout, EnvelopeError>,
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<Self, EnvelopeError> {
        cancellation.check()?;
        let field = field
            .strip_prefix(TAG)
            .ok_or(EnvelopeError::UnsupportedFrame)?;
        let field = field
            .strip_prefix(&ty.object())
            .ok_or(EnvelopeError::DifferentType)?;
        let (number, bytes) = field
            .split_first_chunk()
            .ok_or(EnvelopeError::UnsupportedFrame)?;
        let number = u32::from_le_bytes(*number);
        let format = NonZeroU32::new(number).ok_or(EnvelopeError::UnsupportedFormat(number))?;
        let layout = select(format)?;
        layout.check_identity(super::StorageIdentity { ty, format })?;
        layout.check_length(bytes.len())?;
        let mut payload = BudgetedVec::new(memory);
        payload.reserve(bytes.len())?;
        for chunk in bytes.chunks(crate::image_io::CHUNK) {
            cancellation.check()?;
            payload.extend_from_slice(chunk)?;
        }
        Self::encoded(layout, payload)
    }
}
