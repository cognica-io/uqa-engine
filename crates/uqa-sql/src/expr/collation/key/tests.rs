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
