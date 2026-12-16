//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed-width operator records use the same bounded input as casts and transforms.

use super::*;
use uqa_core::{image_io::ImageDecodeWindow, memory::MemoryBudget, CancellationToken};

fn sample() -> StoredOperator {
    let operand = NonZeroU32::new(OperandType::Int4 as u32).unwrap();
    let oid = NonZeroU32::new(51_001).unwrap();
    StoredOperator {
        oid,
        namespace: NonZeroU32::new(51_000).unwrap(),
        symbol: OperatorSymbol::new("+#").unwrap(),
        owner: RoleIdentity::BOOTSTRAP,
        arguments: OperatorArguments {
            left: Some(operand),
            right: operand,
        },
        links: OperatorLinks {
            commutator: Some(oid),
            negator: NonZeroU32::new(51_002),
        },
        implementation: Some(OperatorImplementation {
            function: NonZeroU32::new(51_003).unwrap(),
            result: NonZeroU32::new(OperandType::Bool as u32).unwrap(),
            restriction: NonZeroU32::new(51_004),
            join: NonZeroU32::new(51_005),
            hashes: true,
            merges: true,
        }),
        temporary: false,
    }
}

#[test]
fn symbol_preserves_one_complete_operator_token() {
    for name in ["", "name", "!! ", "/*", "--", "+-", "a.!!", "##\0?", "# q"] {
        assert!(OperatorSymbol::new(name).is_none(), "{name}");
    }
    for name in ["+", "!!", "+#", "#+", "@?", "><", "!><"] {
        assert_eq!(OperatorSymbol::new(name).unwrap().as_str(), name);
    }
}

#[test]
fn reject_broken_identities_links_flags_and_padding() {
    let row = sample();
    let fields = row.fields(row.oid.get());
    assert_eq!(
        StoredOperator::from_fields(fields),
        Some((row.oid.get(), row))
    );
    for (index, bad) in [
        (0, 0),
        (1, 0),
        (2, 0),
        (3, 0),
        (4, 0),
        (6, row.oid.get()),
        (7, 0),
        (8, 0),
        (11, u32::MAX),
        (fields.len() - 1, 1),
    ] {
        let mut changed = fields;
        changed[index] = bad;
        assert!(StoredOperator::from_fields(changed).is_none(), "{index}");
    }
}

#[test]
fn bounded_input_preserves_both_directions_and_rejects_truncation() {
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(1 << 20);
    let inputs = MemoryBudget::new(1 << 20);
    let mut bytes = Vec::new();
    {
        let row = sample();
        let shell = StoredOperator {
            oid: row.links.negator.unwrap(),
            symbol: OperatorSymbol::new("!+#").unwrap(),
            links: OperatorLinks {
                commutator: None,
                negator: Some(row.oid),
            },
            implementation: None,
            ..row
        };
        let mut registry = Operators::with_budget(&memory);
        for entry in [row, shell] {
            registry.insert(entry.oid.get(), entry).unwrap();
        }
        let control = ProductionControl::new(&memory, &token, &token);
        registry
            .capture(&control)
            .unwrap()
            .write_image(&mut bytes, &token)
            .unwrap();
        let mut decoder = Operators::image_input(&inputs, &memory, &token).unwrap();
        let mut reader = bytes.as_slice();
        let restored = loop {
            let before = reader.len();
            let step = decoder
                .advance_with_window(&mut reader, 1, ImageDecodeWindow { bytes: 1, steps: 1 })
                .unwrap();
            assert!(before - reader.len() <= 1);
            if let Some(value) = step {
                break value;
            }
        };
        assert!(reader.is_empty());
        assert!(registry.iter().eq(restored.iter()));
    }
    assert_eq!(memory.used(), 0);
    assert_eq!(inputs.used(), 0);
    for end in 0..bytes.len() {
        assert!(
            Operators::read_image(&mut &bytes[..end], &memory, &token).is_err(),
            "{end}"
        );
        assert_eq!(memory.used(), 0);
    }
    let width = StoredOperator::WIDTH * size_of::<u32>();
    let last = bytes.len() - width;
    bytes.copy_within(last - width..last, last);
    let Err(error) = Operators::read_image(&mut bytes.as_slice(), &memory, &token) else {
        panic!("duplicate operator")
    };
    assert_eq!(error.sqlstate(), Some("XX001"));
    assert_eq!(memory.used(), 0);
}
