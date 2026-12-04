//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::fmt::Write;
use uqa_core::{memory::MemoryBudget, CancellationToken};

#[test]
fn sort_keys_match_icu4c_76() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!("icu76.json")).unwrap();
    let memory = MemoryBudget::new(128 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let mut mismatches = Vec::new();
    for group in fixture.as_array().unwrap() {
        let locale = group["locale"].as_str().unwrap();
        let collation = DeclaredICU::open(locale, None, false, &control).unwrap();
        for (input, expected) in group["keys"].as_object().unwrap() {
            let bytes = collation.sort_key(input, &control).unwrap();
            let mut actual = String::new();
            for byte in bytes.iter() {
                write!(actual, "{byte:02x}").unwrap();
            }
            if expected.as_str() != Some(&actual) {
                mismatches.push(format!("{locale} {input:?}: {actual} != {expected}"));
            }
            drop(bytes);
            assert_eq!(memory.used(), 0);
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn sort_keys_observe_memory_and_cancellation() {
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(256);
    let control = ProductionControl::new(&memory, &token, &token);
    let locale = DeclaredICU::open("und-u-ks-identic", None, false, &control).unwrap();
    let error = locale.sort_key(&"é".repeat(512), &control).unwrap_err();
    assert_eq!(error.sqlstate(), Some("53200"));
    assert_eq!(memory.used(), 0);
    token.cancel();
    let error = locale.sort_key("", &control).unwrap_err();
    assert_eq!(error.sqlstate(), Some("57014"));
    assert_eq!(memory.used(), 0);
}

#[test]
fn rule_sort_keys_match_icu4c_76() {
    let memory = MemoryBudget::new(1024 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let mut failures = Vec::new();
    let rows: Vec<_> = include_str!("icu76-rule-keys.tsv")
        .lines()
        .skip(1)
        .map(|line| {
            let [locale, rules, value, key]: [&str; 4] =
                line.split('\t').collect::<Vec<_>>().try_into().unwrap();
            ((locale, rules), value, key)
        })
        .collect();
    for group in rows.chunk_by(|a, b| a.0 == b.0) {
        let (locale, rules) = group[0].0;
        match DeclaredICU::open(locale, Some(rules), false, &control) {
            Err(error) => failures.push(format!("{locale} {rules:?}: {error}")),
            Ok(collation) => {
                for &(_, value, expected) in group {
                    let bytes = collation.sort_key(value, &control).unwrap();
                    let mut actual = String::new();
                    for b in bytes.iter() {
                        write!(actual, "{b:02x}").unwrap();
                    }
                    if expected != actual {
                        failures.push(format!(
                            "{locale} {rules:?} {value:?}: {actual} != {expected}"
                        ));
                    }
                }
                for &(_, left, left_key) in group {
                    for &(_, right, right_key) in group {
                        let order = collation.compare(left, right, &control).unwrap();
                        if order != left_key.cmp(right_key) {
                            failures.push(format!(
                                "{locale} {rules:?} {left:?} versus {right:?}: {order:?}"
                            ));
                        }
                    }
                }
            }
        }
        assert_eq!(memory.used(), 0);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn script_order_and_text_hashes_match_postgresql() {
    let rows: Vec<_> = include_str!("pg18-script-order.tsv")
        .lines()
        .skip(1)
        .map(|row| {
            let mut fields = row.split('\t');
            let locale = fields.next().unwrap();
            let rules = fields.next().filter(|s| !s.is_empty());
            let value = fields.next().unwrap();
            let hash: i32 = fields.next().unwrap().parse().unwrap();
            assert!(fields.next().is_none());
            ((locale, rules), value, hash)
        })
        .collect();
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(128 * 1024);
    let control = ProductionControl::new(&memory, &token, &token);
    for group in rows.chunk_by(|left, right| left.0 == right.0) {
        let (locale, rules) = group[0].0;
        let collation = DeclaredICU::open(locale, rules, false, &control).unwrap();
        for &(_, value, expected) in group {
            let bytes = collation.sort_key(value, &control).unwrap();
            assert_eq!(
                crate::expr::hash_bytes(&bytes) as i32,
                expected,
                "{locale} {rules:?} {value:?}"
            );
        }
        for pair in group.windows(2) {
            let (left, right) = (pair[0].1, pair[1].1);
            let order = collation.compare(left, right, &control).unwrap();
            assert!(
                order.then_with(|| left.cmp(right)).is_lt(),
                "{locale} {rules:?} {left:?} {right:?}"
            );
        }
        drop(collation);
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn script_order_compilation_observes_the_statement_budget_and_cancellation() {
    let memory = MemoryBudget::new(32);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&memory, &original, &invoking);
    let compile = || {
        DeclaredICU::open(
            "und",
            Some("[reorder Deva Beng Hira Arab]"),
            false,
            &control,
        )
    };
    assert_eq!(compile().err().unwrap().sqlstate(), Some("53200"));
    assert_eq!(memory.used(), 0);
    invoking.cancel();
    assert_eq!(compile().err().unwrap().sqlstate(), Some("57014"));
    assert_eq!(memory.used(), 0);
}
