//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Only a live validated value can be written into a private spill record.
//! Keep its canonical frame intact, including the database, type incarnation
//! and format. Verify the whole frame before publication. Persistent images
//! and wire input use their selected package codecs at their own boundaries.

use crate::{
    physical::{ExecError, ExecResult},
    spill::format::spill_error,
};
use sha2::{Digest, Sha256};
use uqa_core::{
    extensions::{EnvelopeError, ExtensionFrame, ExtensionValue, StorageLayout},
    image_io::{ImageIoError, CHUNK},
    memory::ProductionControl,
    ValueRetentionError,
};

type Checksum = sha2::digest::Output<Sha256>;

fn checksum<E>(
    parts: &[&[u8]],
    mut visit: impl FnMut(&[u8]) -> Result<(), E>,
) -> Result<Checksum, E> {
    let mut hash = Sha256::new();
    for part in parts {
        for chunk in part.chunks(CHUNK) {
            visit(chunk)?;
            hash.update(chunk);
        }
    }
    Ok(hash.finalize())
}

fn frame_size(parts: &[&[u8]]) -> ExecResult<usize> {
    parts.iter().try_fold(0usize, |total, part| {
        total
            .checked_add(part.len())
            .ok_or_else(|| spill_error("extension frame size overflow"))
    })
}

pub(super) fn add_size(total: &mut usize, value: &ExtensionValue) -> ExecResult<()> {
    let bytes = value
        .identity()
        .frame_parts(value.payload(), frame_size)
        .map_err(error)??;
    super::encode::add_size(
        total,
        size_of::<u64>() + size_of::<Checksum>(),
        "extension frame length and checksum",
    )?;
    super::encode::add_size(total, bytes, "extension frame")
}

pub(super) fn write(
    value: &ExtensionValue,
    mut emit: impl FnMut(&[u8]) -> ExecResult<()>,
) -> ExecResult<()> {
    value
        .identity()
        .frame_parts(value.payload(), |parts| {
            let length = u64::try_from(frame_size(parts)?)
                .map_err(|_| spill_error("extension frame length exceeds u64"))?;
            emit(&length.to_le_bytes())?;
            let digest = checksum(parts, &mut emit)?;
            emit(&digest)
        })
        .map_err(error)?
}

fn error(error: EnvelopeError) -> ExecError {
    match error {
        EnvelopeError::Memory(e) | EnvelopeError::Image(ImageIoError::Memory(e)) => {
            ValueRetentionError::from(e).into()
        }
        EnvelopeError::Cancelled(e) | EnvelopeError::Image(ImageIoError::Cancelled(e)) => {
            ValueRetentionError::from(e).into()
        }
        _ => spill_error(format!("invalid extension spill frame: {error}")),
    }
}

pub(super) fn read(
    bytes: &[u8],
    expected: [u8; size_of::<Checksum>()],
    control: &ProductionControl<'_>,
) -> ExecResult<ExtensionValue> {
    let mut reader = bytes;
    let value = control
        .decode_image(&mut reader, async |mut input| {
            let frame = ExtensionFrame::read_selected(&mut input, |identity| {
                Ok(StorageLayout {
                    identity,
                    maximum_bytes: bytes.len(),
                })
            })
            .await?;
            frame.validate(input.cancellation, |identity, payload| {
                let digest = identity.frame_parts(payload, |parts| {
                    checksum(parts, |_| control.check_cancellation())
                })??;
                if digest[..] != expected {
                    return Err(EnvelopeError::UnsupportedFrame);
                }
                Ok(())
            })
        })
        .map_err(error)?;
    if !reader.is_empty() {
        return Err(spill_error("trailing bytes in extension spill frame"));
    }
    control.check()?;
    Ok(value)
}
