//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use serde::Deserialize;
use uqa_core::memory::MemoryBudget;
use uqa_core::CancellationToken;

fn parse(pattern: &str, control: ProductionControl<'_>) -> Result<RuleSet, SQLError> {
    Parser {
        reader: RuleReader {
            locale: "und",
            rules: pattern,
            rest: pattern,
            control,
        },
        program: ProductionVec::new(control),
    }
    .parse()
}

#[derive(Deserialize)]
struct Reference {
    pattern: String,
    status: i32,
    #[serde(default)]
    contains: Vec<u32>,
}

#[test]
fn set_syntax_and_membership_match_icu() {
    let control = ProductionControl::uncontrolled();
    for line in include_str!("icu76-membership.jsonl").lines() {
        let sample: Reference = serde_json::from_str(line).unwrap();
        let set = parse(&sample.pattern, control);
        assert_eq!(
            set.is_ok(),
            sample.status <= 0,
            "{:?}: {set:?}",
            sample.pattern
        );
        if let Ok(set) = set {
            for code in [
                9,
                65,
                97,
                99,
                0x301,
                0x391,
                0xe40,
                0x4e00,
                0xd800,
                0x1f469,
                u32::from(char::MAX),
            ] {
                assert_eq!(
                    set.contains(code, &control).unwrap(),
                    sample.contains.contains(&code),
                    "{:?}, U+{code:04X}",
                    sample.pattern
                );
            }
        }
    }
}

#[test]
fn nesting_and_scratch_follow_the_icu_and_statement_limits() {
    let nested = |levels| format!("{}a{}", "[".repeat(levels), "]".repeat(levels));
    let control = ProductionControl::uncontrolled();
    assert!(parse(&nested(MAX_DEPTH + 1), control)
        .unwrap()
        .contains(u32::from('a'), &control)
        .unwrap());
    assert_eq!(
        parse(&nested(MAX_DEPTH + 2), control)
            .unwrap_err()
            .sqlstate(),
        Some("22023")
    );
    let memory = MemoryBudget::new(128);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let controlled = ProductionControl::new(&memory, &original, &invoking);
    assert_eq!(
        parse(&nested(64), controlled).unwrap_err().sqlstate(),
        Some("53200")
    );
    assert_eq!(memory.used(), 0);
    original.cancel();
    assert_eq!(
        parse("[a]", controlled).unwrap_err().sqlstate(),
        Some("57014")
    );
    let set = parse("[a-z]", control).unwrap();
    assert_eq!(
        set.contains(65, &controlled).unwrap_err().sqlstate(),
        Some("57014")
    );
}
