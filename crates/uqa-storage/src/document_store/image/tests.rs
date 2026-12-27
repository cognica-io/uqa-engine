//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::mvcc::{MultiXactStatus, TupleVersionMark, TupleXmax};
use crate::{document_store::Document, DocumentStore, MemoryDocumentStore, ReadOnlySnapshot};
use std::collections::BTreeMap;
use uqa_core::{DatumValue, RecordValue};

mod input;
mod stream;

#[test]
fn image_versions_preserve_legacy_rows_and_the_location_of_each_new_tuple() {
    let control = StorageReadControl::with_limit(1 << 20);
    let fields = Document::from([("tuple_location".into(), Value::Int(-7))]);
    let location = TupleLocation::new(u32::MAX - 1, 123).unwrap();
    for legacy in [
        DocumentMetadata::default(),
        DocumentMetadata::with_tuple_xmin(u32::MAX),
    ] {
        let located = legacy.with_tuple_location(location);
        for (metadata, version) in [
            (legacy, MAGIC),
            (located, LOCATED_MAGIC),
            (located.with_index_root_offset(4).unwrap(), HEADER_MAGIC),
            (legacy.with_tuple_command_id(0), HEADER_MAGIC),
            (located.with_tuple_command_id(u32::MAX - 1), HEADER_MAGIC),
            (
                located.with_tuple_mark(TupleVersionMark {
                    xmax: TupleXmax::MultiXact(u32::MAX.try_into().unwrap()),
                    retiring_command: None,
                }),
                HEADER_MAGIC,
            ),
            (
                located.with_tuple_mark(TupleVersionMark {
                    xmax: TupleXmax::single(41.try_into().unwrap(), MultiXactStatus::Update),
                    retiring_command: Some(0),
                }),
                HEADER_MAGIC,
            ),
        ] {
            let mut bytes = Vec::new();
            write(
                fields.iter().map(|(name, value)| (name.as_str(), value)),
                metadata,
                &mut bytes,
                &control,
            )
            .unwrap();
            assert_eq!(&bytes[..8], version);
            let decoded = decode_document_image(&bytes, &control).unwrap();
            assert_eq!(decoded.metadata(), metadata);
            assert_eq!(decoded.fields(), &fields);
            let header = DocumentImageHeader::from(metadata);
            let (stored, remaining) = DocumentImageHeader::split(&bytes).unwrap();
            assert_eq!(stored, metadata);
            assert_eq!(remaining, &bytes[header.as_ref().len()..]);
            assert_eq!(
                DocumentImageHeader::decode(header.as_ref()).unwrap(),
                metadata
            );
            assert!(DocumentImageHeader::decode(&bytes).is_err());
            if version == HEADER_MAGIC {
                for flag in [0, u8::MAX] {
                    let mut invalid = header.as_ref().to_vec();
                    invalid[HEADER_MAGIC.len()] = flag;
                    assert!(DocumentImageHeader::decode(&invalid).is_err());
                }
            }
            for length in 0..header.as_ref().len() {
                assert!(DocumentImageHeader::split(&bytes[..length]).is_err());
            }
            if metadata.tuple_location().is_some() {
                let offset = 9 + 4 * usize::from(legacy.tuple_xmin().is_some());
                for length in 0..6 {
                    assert!(decode_document_image(&bytes[..offset + length], &control).is_err());
                }
                bytes[offset..offset + 6].fill(0);
                assert!(decode_document_image(&bytes, &control).is_err());
            }
        }
    }
}

#[test]
fn marked_images_preserve_the_observed_command_and_validate_the_xmax_namespace() {
    let original = DocumentMetadata::with_tuple_xmin(39).with_tuple_command_id(7);
    let locker = TupleXmax::single(41.try_into().unwrap(), MultiXactStatus::ForNoKeyUpdate);
    let group = TupleXmax::MultiXact(41.try_into().unwrap());
    for (xmax, outgoing, expected) in [(locker, None, 7), (group, Some(0), 0)] {
        let observed = original.with_tuple_mark(TupleVersionMark {
            xmax,
            retiring_command: outgoing,
        });
        let header = DocumentImageHeader::from(observed);
        let decoded = DocumentImageHeader::decode(header.as_ref()).unwrap();
        assert_eq!(decoded.tuple_xmax(), Some(xmax));
        assert_eq!(decoded.tuple_command_id(), Some(expected));
        assert_eq!(original.tuple_command_id(), Some(7));
        assert!(original.tuple_xmax().is_none());
        let bare = DocumentMetadata::default().with_tuple_mark(TupleVersionMark {
            xmax,
            retiring_command: None,
        });
        let mut bytes = DocumentImageHeader::from(bare).as_ref().to_vec();
        let tag = HEADER_MAGIC.len() + 1;
        bytes[tag..].fill(0);
        assert!(DocumentImageHeader::decode(&bytes).is_err());
        bytes[tag] = u8::MAX;
        bytes[tag + 1] = 1;
        assert!(DocumentImageHeader::decode(&bytes).is_err());
    }
}

#[test]
fn document_image_headers_keep_typed_cancellation_between_io_attempts() {
    struct Interrupted {
        token: uqa_core::CancellationToken,
        calls: usize,
        partial: bool,
    }
    impl Read for Interrupted {
        fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
            self.calls += 1;
            if self.calls == 1 {
                self.token.cancel();
                if self.partial {
                    output[0] = b'U';
                    return Ok(1);
                }
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            output.fill(0);
            Ok(output.len())
        }
    }
    impl Write for Interrupted {
        fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            if self.calls == 1 {
                self.token.cancel();
                if self.partial {
                    return Ok(1);
                }
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            Ok(input.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    for partial in [false, true] {
        let control = StorageReadControl::with_limit(1024);
        let mut io = Interrupted {
            token: control.cancellation().clone(),
            calls: 0,
            partial,
        };
        assert!(matches!(
            read_document_image(&mut io, &control),
            Err(StorageBackendError::Cancelled(_))
        ));
        assert_eq!(io.calls, 1);
        control.cancellation().reset();
        io.calls = 0;
        assert!(matches!(
            write(
                std::iter::empty(),
                DocumentMetadata::default(),
                &mut io,
                &control,
            ),
            Err(StorageBackendError::Cancelled(_))
        ));
        assert_eq!(io.calls, 1);
        assert_eq!(control.memory().used(), 0);
    }
}

fn encode(store: &dyn DocumentStore, id: u64, control: &StorageReadControl) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let written = store
        .write_image_document(id, &mut bytes, control)
        .unwrap()?;
    assert_eq!(written, bytes.len() as u64);
    Some(bytes)
}

#[test]
fn memory_document_images_preserve_captured_rows_metadata_and_future_writes() {
    let control = StorageReadControl::with_limit(1 << 20);
    let expected = StoredDocument::with_metadata(
        Document::from([
            ("xmin".into(), Value::Str("user field".into())),
            ("\0uqa.system.xmin".into(), Value::Int(-9)),
            (
                "tag".into(),
                Value::Map(BTreeMap::from([(
                    "$uqa_type".into(),
                    Value::Str("void".into()),
                )])),
            ),
            (
                "lazy".into(),
                Value::Datum(DatumValue::new(25, u32::MAX, vec![0, 255])),
            ),
            (
                "record".into(),
                Value::Record(RecordValue::from_parts(
                    vec![("same".into(), Value::Void), ("same".into(), Value::Null)],
                    Some(400),
                )),
            ),
        ]),
        DocumentMetadata::with_tuple_xmin(u32::MAX),
    );
    let mut source = MemoryDocumentStore::new();
    source.put_stored(7, expected.clone()).unwrap();
    source.put_stored(1, StoredDocument::default()).unwrap();
    let retained = ReadOnlySnapshot::new(source.snapshot().unwrap());
    source.delete(7).unwrap();
    source
        .put_stored(
            7,
            StoredDocument::new(Document::from([("new layout".into(), Value::Int(19))])),
        )
        .unwrap();
    source.clear().unwrap();
    drop(source);
    let bytes = encode(&retained, 7, &control).unwrap();
    assert_eq!(&bytes[..13], b"UQADOC01\x01\xff\xff\xff\xff");
    let decoded = decode_document_image(&bytes, &control).unwrap();
    assert_eq!(&*decoded, &expected);
    let (document, reservation) = decoded.into_parts();
    let mut restored = MemoryDocumentStore::new();
    restored.put_stored(7, document).unwrap();
    // The explicit ordinary store now owns the imported row; its caller releases staging admission.
    drop(reservation);
    assert_eq!(restored.get_stored(7).unwrap(), Some(expected));
    restored
        .put(7, Document::from([("later".into(), Value::Int(42))]))
        .unwrap();
    assert_eq!(
        restored.get_metadata(7).unwrap(),
        Some(DocumentMetadata::with_tuple_xmin(u32::MAX))
    );
    let empty = encode(&retained, 1, &control).unwrap();
    assert_eq!(&empty[..9], b"UQADOC01\0");
    assert_eq!(
        *decode_document_image(&empty, &control).unwrap(),
        StoredDocument::default()
    );
    assert!(encode(&retained, 999, &control).is_none());
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn memory_document_image_export_streams_large_borrowed_values() {
    let mut store = MemoryDocumentStore::new();
    store
        .put(
            1,
            Document::from([
                ("bytes".into(), Value::Bytes(vec![7; 2 << 20])),
                ("text".into(), Value::Str("a".repeat(2 << 20))),
            ]),
        )
        .unwrap();
    let control = StorageReadControl::with_limit(512);
    let retained = store.snapshot().unwrap();
    drop(store);
    let allocations = allocation_counter::measure(|| {
        let size = retained
            .write_image_document(1, &mut std::io::sink(), &control)
            .unwrap()
            .unwrap();
        assert!(size > 4 << 20);
    });
    assert!(allocations.bytes_total < 2048, "{allocations:?}");
    assert_eq!(control.memory().used(), 0);
    let bytes = encode(retained.as_ref(), 1, &control).unwrap();
    assert!(matches!(
        decode_document_image(&bytes, &control),
        Err(StorageBackendError::Memory(_))
    ));
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn memory_document_images_reject_incomplete_invalid_and_underfunded_input() {
    let mut source = MemoryDocumentStore::new();
    source
        .put_stored(
            1,
            StoredDocument::with_metadata(
                Document::from([("name".into(), Value::Str("payload".into()))]),
                DocumentMetadata::with_tuple_xmin(0),
            ),
        )
        .unwrap();
    let control = StorageReadControl::with_limit(4096);
    let bytes = encode(&source, 1, &control).unwrap();
    for end in 0..bytes.len() {
        assert!(decode_document_image(&bytes[..end], &control).is_err());
        assert_eq!(control.memory().used(), 0);
    }
    for offset in [7, 8, 20, 21] {
        let mut bad = bytes.clone();
        bad[offset] = 255;
        assert!(decode_document_image(&bad, &control).is_err());
        assert_eq!(control.memory().used(), 0);
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(decode_document_image(&trailing, &control).is_err());
    let denied = StorageReadControl::with_limit(1);
    assert!(matches!(
        decode_document_image(&bytes, &denied),
        Err(StorageBackendError::Memory(_))
    ));
    assert_eq!(denied.memory().used(), 0);
    control.cancellation().cancel();
    assert!(matches!(
        decode_document_image(&bytes, &control),
        Err(StorageBackendError::Cancelled(_))
    ));
    let mut output = Vec::new();
    assert!(matches!(
        source.write_image_document(1, &mut output, &control),
        Err(StorageBackendError::Cancelled(_))
    ));
    assert!(output.is_empty());
    assert_eq!(control.memory().used(), 0);
}
