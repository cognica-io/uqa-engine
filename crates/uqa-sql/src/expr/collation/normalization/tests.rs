//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Digests from `PostgreSQL` 18.4 over every Unicode scalar permitted in UTF8 text,
//! in code point order. Each mapping is separated by chr(1), a starter that
//! never combines. Assignment uses the byte 1 or 0 in the same order.

use super::*;
use sha2::{Digest, Sha256};
use uqa_core::{memory::MemoryBudget, CancellationToken};

#[test]
fn unicode_forms_match_postgresql_on_every_text_scalar() {
    let expected = [
        (
            Form::NFC,
            "99704a43ad5069e3ef80ef17d8a24bdca6388604aebf1c281e94695041e054c4",
        ),
        (
            Form::NFD,
            "063de2d41ec64375e124e1707d10989e4d533b7c8ffea2ffe2253e7a4aaa9769",
        ),
        (
            Form::NFKC,
            "b8c5748437fe25eb29bdd67aecdf9d01e18fdf0e6865f73a7d3f67d70815141f",
        ),
        (
            Form::NFKD,
            "64a14bdc7a386bb8ce44e78ae5ad730177860acaa931871d87e70d9d0de9c635",
        ),
    ];
    let mut assignments = Sha256::new();
    let mut output = expected.map(|_| Sha256::new());
    let mut input = String::new();
    let mut count = 0;
    let mut chars = (1..=u32::from(char::MAX))
        .filter_map(char::from_u32)
        .peekable();
    let control = ProductionControl::uncontrolled();
    while let Some(ch) = chars.next() {
        let more = chars.peek().is_some();
        count += 1;
        input.push(ch);
        let mut bytes = [0; 4];
        let flag = assigned(ch.encode_utf8(&mut bytes), &control).unwrap();
        assignments.update(if flag { b"1" } else { b"0" });
        if more {
            input.push('\x01');
        }
        if more && input.len() < 8192 {
            continue;
        }
        for ((form, _), digest) in expected.iter().zip(&mut output) {
            let result = form.convert(&input, false, &control).unwrap();
            let Value::Str(text) = &*result else {
                panic!("text result")
            };
            digest.update(text.as_bytes());
        }
        input.clear();
    }
    assert_eq!(count, 1_112_063_usize);
    assert_eq!(
        format!("{:x}", assignments.finalize()),
        "6c2c34031f50f1f4d9bc4a40dd1777d08dc84410b136c4457a9e499cd8f48d74"
    );
    for ((form, want), digest) in expected.iter().zip(output) {
        assert_eq!(format!("{:x}", digest.finalize()), *want, "{form:?}");
    }
}

#[test]
fn unicode_forms_admit_combining_runs_and_output_and_release_both_on_failure() {
    let token = CancellationToken::new();
    let marks = "a\u{301}\u{327}".repeat(512);
    let args = [Value::Str(marks)];
    for name in ["normalize", "is_normalized"] {
        let budget = MemoryBudget::new(16);
        let control = ProductionControl::new(&budget, &token, &token);
        let err = unicode_call(name, None, args.iter(), &control)
            .unwrap()
            .unwrap_err();
        assert_eq!(err.sqlstate(), Some("53200"));
        assert_eq!(budget.used(), 0);
    }
    let budget = MemoryBudget::new(1 << 20);
    let control = ProductionControl::new(&budget, &token, &token);
    let output = unicode_call("normalize", None, args.iter(), &control)
        .unwrap()
        .unwrap();
    assert!(output.reserved_bytes() > 0);
    assert_eq!(budget.used(), output.reserved_bytes());
    drop(output);
    assert_eq!(budget.used(), 0);
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    for (source, invoking) in [(&cancelled, &token), (&token, &cancelled)] {
        let control = ProductionControl::new(&budget, source, invoking);
        for name in ["normalize", "is_normalized", "unicode_assigned"] {
            let err = unicode_call(name, None, args.iter(), &control)
                .unwrap()
                .unwrap_err();
            assert_eq!(err.sqlstate(), Some("57014"));
            assert_eq!(budget.used(), 0);
        }
    }
}
