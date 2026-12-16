//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{image_io::ImageDecodeWindow, memory::MemoryBudget, CancellationToken};

fn identifier(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).unwrap()
}

fn entry(oid: u32, conversion: CastConversion, context: CastContext) -> StoredCast {
    StoredCast {
        oid: identifier(oid),
        conversion,
        context,
        temporary: false,
    }
}

#[test]
fn context_is_ordered_by_invocation_site() {
    use CastContext::{Assignment, Explicit, Implicit};
    for (declaration, permitted) in [
        (Explicit, [true, false, false]),
        (Assignment, [true, true, false]),
        (Implicit, [true, true, true]),
    ] {
        assert_eq!(
            [Explicit, Assignment, Implicit].map(|site| declaration.admits(site)),
            permitted
        );
    }
}

#[test]
fn method_identity_and_arity_must_agree() {
    let key = CastKey::new(51_000, 51_001).unwrap();
    let row = entry(
        52_000,
        CastConversion::Function {
            oid: identifier(53_000),
            arguments: 3,
        },
        CastContext::Implicit,
    );
    let fields = row.fields(key);
    assert_eq!(StoredCast::from_fields(fields), Some((key, row)));
    for (index, bad) in [
        (0, 0),
        (1, 0),
        (2, 0),
        (3, 0),
        (4, u32::from(b'x')),
        (5, u32::from(b'i')),
        (5, u32::from(b'b')),
        (6, 4),
        (6, 0),
    ] {
        let mut changed = fields;
        changed[index] = bad;
        assert!(StoredCast::from_fields(changed).is_none(), "{changed:?}");
    }
    let mut same = fields;
    same[2] = same[1];
    assert!(StoredCast::from_fields(same).is_some());
    same[6] = 1;
    assert!(StoredCast::from_fields(same).is_none());
}

#[test]
fn each_cast_method_survives_bounded_input_and_duplicate_oids_are_rejected() {
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(1 << 20);
    let inputs = MemoryBudget::new(1 << 20);
    let mut bytes = Vec::new();
    {
        let control = ProductionControl::new(&memory, &token, &token);
        let mut registry = Casts::with_budget(&memory);
        for (index, conversion) in [
            CastConversion::Binary,
            CastConversion::Function {
                oid: identifier(54_000),
                arguments: 2,
            },
            CastConversion::InputOutput,
        ]
        .into_iter()
        .enumerate()
        {
            let index = u32::try_from(index).unwrap();
            registry
                .insert(
                    CastKey::new(51_000 + index, 52_000).unwrap(),
                    entry(53_000 + index, conversion, CastContext::Assignment),
                )
                .unwrap();
        }
        registry
            .capture(&control)
            .unwrap()
            .write_image(&mut bytes, &token)
            .unwrap();
        let mut reader = bytes.as_slice();
        let mut decoder = Casts::image_input(&inputs, &memory, &token).unwrap();
        let restored = loop {
            let before = reader.len();
            let completed = decoder
                .advance_with_window(&mut reader, 1, ImageDecodeWindow { bytes: 1, steps: 1 })
                .unwrap();
            assert!(before - reader.len() <= 1);
            if let Some(result) = completed {
                break result;
            }
        };
        assert!(reader.is_empty());
        assert!(registry.iter().eq(restored.iter()));
        assert!(restored.budget().shares_allowance(&memory));
    }
    assert_eq!(memory.used(), 0);
    assert_eq!(inputs.used(), 0);
    {
        let cancelled = CancellationToken::new();
        let mut reader = bytes.as_slice();
        let mut decoder = Casts::image_input(&inputs, &memory, &cancelled).unwrap();
        let window = ImageDecodeWindow { bytes: 1, steps: 1 };
        while reader.len() > bytes.len() / 2 {
            assert!(decoder
                .advance_with_window(&mut reader, 1, window)
                .unwrap()
                .is_none());
        }
        cancelled.cancel();
        let Err(error) = decoder.advance_with_window(&mut reader, 1, window) else {
            panic!("cancelled cast input advanced")
        };
        assert_eq!(error.sqlstate(), Some("57014"));
    }
    assert_eq!(memory.used(), 0);
    assert_eq!(inputs.used(), 0);
    for end in 0..bytes.len() {
        assert!(
            Casts::read_image(&mut &bytes[..end], &memory, &token).is_err(),
            "{end}"
        );
        assert_eq!(memory.used(), 0);
    }
    let width = StoredCast::WIDTH * std::mem::size_of::<u32>();
    let last = bytes.len() - width;
    bytes.copy_within(
        last - width..last - width + std::mem::size_of::<u32>(),
        last,
    );
    let Err(error) = Casts::read_image(&mut &bytes[..], &memory, &token) else {
        panic!("duplicate cast OID")
    };
    assert_eq!(error.sqlstate(), Some("XX001"));
    assert_eq!(memory.used(), 0);
}
