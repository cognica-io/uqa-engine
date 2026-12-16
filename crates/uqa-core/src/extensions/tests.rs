//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::image_io::ImageDecodeWindow;

fn layout() -> StorageLayout {
    StorageLayout {
        identity: StorageIdentity {
            ty: ExtensionTypeIdentity::new(DatabaseId::from_bytes([1; 16]), [2; 16]).unwrap(),
            format: NonZeroU32::MIN,
        },
        maximum_bytes: 1024,
    }
}

fn frame(memory: &MemoryBudget, data: &[u8]) -> Result<ExtensionFrame, EnvelopeError> {
    let mut bytes = BudgetedVec::new(memory);
    bytes.extend_from_slice(data)?;
    ExtensionFrame::encoded(layout(), bytes)
}

fn accept(identity: StorageIdentity, payload: &[u8]) -> Result<(), EnvelopeError> {
    let reader = layout();
    reader.check_identity(identity)?;
    reader.check_length(payload.len())
}

fn image(data: &[u8]) -> Vec<u8> {
    let memory = MemoryBudget::new(64 << 10);
    let token = CancellationToken::new();
    let mut output = Vec::new();
    frame(&memory, data)
        .unwrap()
        .validate(&token, accept)
        .unwrap()
        .write_frame(&mut ImageOutput {
            writer: &mut output,
            cancellation: &token,
            written: 0,
        })
        .unwrap();
    assert_eq!(memory.used(), 0);
    output
}

#[test]
fn assignment_and_retirement_follow_the_last_shared_payload() {
    let memory = MemoryBudget::new(64 << 10);
    let token = CancellationToken::new();
    let input = frame(&memory, b"payload").unwrap();
    let allocation = input.payload().as_ptr();
    let first = input.validate(&token, accept).unwrap();
    assert_eq!(first.payload().as_ptr(), allocation);
    let second = first.clone();
    assert_eq!(memory.used(), second.reserved_bytes());
    assert_eq!(first.representation_cmp(&second), Ordering::Equal);
    drop(first);
    assert_eq!(second.payload(), b"payload");
    assert_eq!(memory.used(), second.reserved_bytes());
    drop(second);
    assert_eq!(memory.used(), 0);
}

#[test]
fn decoding_one_byte_at_a_time_consumes_only_the_selected_frame() {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let mut source = image(&[0, 1, 255]);
    source.extend_from_slice(b"next");
    let mut remaining = source.as_slice();
    let mut input = ExtensionFrame::decoder(layout(), &memory, &token).unwrap();
    let mut completed = None;
    for _ in 0..source.len() * 4 {
        let before = remaining.len();
        completed = input
            .advance(&mut remaining, ImageDecodeWindow { bytes: 1, steps: 1 })
            .unwrap();
        assert!(before - remaining.len() <= 1);
        if completed.is_some() {
            break;
        }
    }
    assert_eq!(remaining, b"next");
    let value = completed.unwrap().validate(&token, accept).unwrap();
    assert_eq!(value.identity(), layout().identity);
    assert_eq!(value.payload(), [0, 1, 255]);
    drop(value);
    drop(input);
    assert_eq!(memory.used(), 0);
}

#[test]
fn every_truncated_input_and_retired_prefix_releases_its_charge() {
    let bytes = image(&[123; 40]);
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    for end in 0..bytes.len() {
        let mut prefix = &bytes[..end];
        let decode = ExtensionFrame::decoder(layout(), &memory, &token).unwrap();
        assert!(decode.read(&mut prefix).is_err());
        assert_eq!(memory.used(), 0);
        if end != 0 {
            let mut input = ExtensionFrame::decoder(layout(), &memory, &token).unwrap();
            assert!(input
                .advance(
                    &mut bytes.as_slice(),
                    ImageDecodeWindow {
                        bytes: end,
                        steps: 64
                    }
                )
                .unwrap()
                .is_none());
            drop(input);
            assert_eq!(memory.used(), 0);
        }
    }
}

#[test]
fn mismatched_layout_stops_before_body_allocation_or_domain_validation() {
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(1 << 20);
    let bytes = image(b"opaque");
    for ty in [
        ExtensionTypeIdentity::new(DatabaseId::from_bytes([3; 16]), [2; 16]).unwrap(),
        ExtensionTypeIdentity::new(DatabaseId::from_bytes([1; 16]), [3; 16]).unwrap(),
    ] {
        let mut target = layout();
        target.identity.ty = ty;
        let mut source = bytes.as_slice();
        let result = ExtensionFrame::decoder(target, &memory, &token)
            .unwrap()
            .read(&mut source);
        assert!(matches!(result, Err(EnvelopeError::DifferentType)));
        assert!(source.ends_with(b"opaque"));
    }
    let mut target = layout();
    target.identity.format = NonZeroU32::new(2).unwrap();
    let result = ExtensionFrame::decoder(target, &memory, &token)
        .unwrap()
        .read(&mut bytes.as_slice());
    assert!(matches!(result, Err(EnvelopeError::UnsupportedFormat(1))));
    let mut target = layout();
    target.maximum_bytes = 5;
    let mut source = bytes.as_slice();
    let result = ExtensionFrame::decoder(target, &memory, &token)
        .unwrap()
        .read(&mut source);
    assert!(matches!(result, Err(EnvelopeError::PayloadTooLarge(5))));
    assert_eq!(source, b"opaque");
    assert_eq!(memory.used(), 0);
}

#[test]
fn failed_validation_cancellation_and_allocation_publish_nothing() {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let result = frame(&memory, b"bad")
        .unwrap()
        .validate(&token, |_, _| Err(EnvelopeError::InvalidIdentity));
    assert!(matches!(result, Err(EnvelopeError::InvalidIdentity)));
    assert_eq!(memory.used(), 0);
    let result = frame(&memory, b"cancel").unwrap().validate(&token, |_, _| {
        token.cancel();
        Ok::<_, EnvelopeError>(())
    });
    assert!(matches!(result, Err(EnvelopeError::Cancelled(_))));
    assert_eq!(memory.used(), 0);
    let denied = MemoryBudget::new(0);
    let result = frame(&denied, b"")
        .unwrap()
        .validate(&CancellationToken::new(), accept);
    assert!(matches!(
        result,
        Err(EnvelopeError::Memory(MemoryError::Limit { .. }))
    ));
    assert_eq!(denied.used(), 0);
    assert!(matches!(
        frame(&memory, &[0; 1025]),
        Err(EnvelopeError::PayloadTooLarge(1024))
    ));
    assert_eq!(memory.used(), 0);
}

#[test]
fn unknown_versions_zero_identifiers_and_unbounded_lengths_are_rejected() {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let data = image(b"");
    let read = |mut input: &[u8]| {
        ExtensionFrame::decoder(layout(), &memory, &token)
            .unwrap()
            .read(&mut input)
    };
    let mut corrupt = data.clone();
    corrupt[0] ^= 1;
    assert!(matches!(
        read(&corrupt),
        Err(EnvelopeError::UnsupportedFrame)
    ));
    let mut start = MAGIC.len();
    for count in [
        layout().identity.ty.database().as_bytes().len(),
        layout().identity.ty.object().len(),
    ] {
        let mut corrupt = data.clone();
        corrupt[start..start + count].fill(0);
        assert!(matches!(
            read(&corrupt),
            Err(EnvelopeError::InvalidIdentity)
        ));
        start += count;
    }
    let mut corrupt = data.clone();
    corrupt[start..start + size_of::<u32>()].fill(0);
    assert!(matches!(
        read(&corrupt),
        Err(EnvelopeError::UnsupportedFormat(0))
    ));
    let mut corrupt = data;
    corrupt[start + size_of::<u32>()..].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(read(&corrupt).is_err());
    assert_eq!(memory.used(), 0);
}

#[test]
fn cancelled_decoder_cannot_resume_at_another_owner() {
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(1 << 20);
    let data = image(&[1; 100]);
    let mut source = data.as_slice();
    let mut decoder = ExtensionFrame::decoder(layout(), &memory, &token).unwrap();
    let window = ImageDecodeWindow { bytes: 1, steps: 1 };
    assert!(decoder.advance(&mut source, window).unwrap().is_none());
    token.cancel();
    assert!(matches!(
        decoder.advance(&mut source, window),
        Err(EnvelopeError::Image(ImageIoError::Cancelled(_)))
    ));
    drop(decoder);
    assert_eq!(memory.used(), 0);
}

#[test]
fn host_values_keep_their_charge_and_identity_across_routine_arguments() {
    use crate::{memory::ProductionControl, value_image::write_value_image, Value};
    let memory = MemoryBudget::new(64 << 10);
    let invocation = MemoryBudget::new(64 << 10);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&invocation, &token, &token);
    let typed = |bytes| {
        Value::Extension(
            frame(&memory, bytes)
                .unwrap()
                .validate(&token, accept)
                .unwrap(),
        )
    };
    let first = typed(b"one");
    let charge = memory.used();
    let duplicate = control.copy_value(&first).unwrap();
    assert!(first.has_same_representation(&duplicate));
    assert_eq!(memory.used(), charge);
    assert!(!first.has_same_representation(&typed(b"two")));
    let other = typed(b"other");
    assert_eq!(
        first.cmp_with_control(&other, &control).unwrap(),
        first.cmp(&other)
    );
    drop(other);
    drop(first);
    assert_eq!(memory.used(), charge);
    // A generic serializer cannot select a type's storage codec.
    assert!(serde_json::to_string(&*duplicate).is_err());
    assert!(write_value_image(&duplicate, &mut Vec::new(), &invocation, &token).is_err());
    drop(duplicate);
    assert_eq!(memory.used(), 0);
    assert_eq!(invocation.used(), 0);
}

#[test]
fn tuple_field_preserves_the_installed_object_and_uses_the_owning_database() {
    let memory = MemoryBudget::new(64 << 10);
    let token = CancellationToken::new();
    let bytes = frame(&memory, b"canonical")
        .unwrap()
        .validate(&token, accept)
        .unwrap()
        .tuple_parts(|parts| parts.concat());
    let source = layout();
    let mut restored = source;
    restored.identity.ty =
        ExtensionTypeIdentity::new(DatabaseId::from_bytes([9; 16]), source.identity.ty.object())
            .unwrap();
    let read = |input: &[u8], selected: StorageLayout| {
        ExtensionFrame::from_tuple(
            input,
            selected.identity.ty,
            |_| Ok(selected),
            &memory,
            &token,
        )
    };
    for selected in [source, restored] {
        let value = read(&bytes, selected)
            .unwrap()
            .validate(&token, |identity, body| {
                assert_eq!(body, b"canonical");
                selected.check_identity(identity)
            })
            .unwrap();
        assert_eq!(value.identity(), selected.identity);
    }
    let mut replaced = source;
    replaced.identity.ty =
        ExtensionTypeIdentity::new(source.identity.ty.database(), [3; 16]).unwrap();
    assert!(matches!(
        read(&bytes, replaced),
        Err(EnvelopeError::DifferentType)
    ));
    let mut incompatible = source;
    incompatible.identity.format = NonZeroU32::new(2).unwrap();
    assert!(matches!(
        read(&bytes, incompatible),
        Err(EnvelopeError::UnsupportedFormat(_))
    ));
    let mut small = source;
    small.maximum_bytes = 2;
    assert!(matches!(
        read(&bytes, small),
        Err(EnvelopeError::PayloadTooLarge(2))
    ));
    for cut in 0..(bytes.len() - b"canonical".len()) {
        assert!(read(&bytes[..cut], source).is_err());
    }
    let reject = read(&bytes, source)
        .unwrap()
        .validate(&token, |_, _| Err(EnvelopeError::InvalidIdentity));
    assert!(matches!(reject, Err(EnvelopeError::InvalidIdentity)));
    token.cancel();
    assert!(matches!(
        read(&bytes, source),
        Err(EnvelopeError::Cancelled(_))
    ));
    assert_eq!(memory.used(), 0);
}
