//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn controlled_unicode_preserves_postgresql_normalization_mode() {
    let reference = icu_collator::Collator::try_new(
        icu_collator::CollatorPreferences::default(),
        icu_collator::options::CollatorOptions::default(),
    )
    .unwrap();
    let left = "a\u{301}\u{323}";
    let right = "å";
    // PostgreSQL's built-in follows und-u-kk-false, while ICU4X's complete-string API normalizes this sequence.
    assert_eq!(reference.compare(left, right), Ordering::Greater);
    assert_eq!(
        compare_unicode_with_control(left, right, &ProductionControl::uncontrolled()).unwrap(),
        Ordering::Less
    );
}

#[test]
fn supplementary_han_uses_postgresql_radical_stroke_order() {
    let control = ProductionControl::uncontrolled();
    assert_eq!(
        compare_unicode_with_control("𠀀", "中", &control).unwrap(),
        Ordering::Less
    );
}

#[test]
fn installed_locales_match_postgresql_ordering() {
    #[derive(serde::Deserialize)]
    struct Reference {
        strings: Vec<String>,
        orders: Vec<LocaleOrder>,
    }
    #[derive(serde::Deserialize)]
    struct LocaleOrder {
        locales: Vec<String>,
        order: Vec<usize>,
    }
    let fixture: Reference = serde_json::from_str(include_str!("pg18-icu-orders.json")).unwrap();
    let values: Vec<_> = fixture
        .strings
        .into_iter()
        .map(uqa_core::Value::Str)
        .collect();
    let mut checked = std::collections::BTreeSet::new();
    let mut differences = Vec::new();
    for group in fixture.orders {
        assert_eq!(
            group
                .order
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>(),
            (0..values.len()).collect()
        );
        for name in group.locales {
            let installed =
                crate::catalog::collations::system_collation_named(&format!("{name}-x-icu"))
                    .unwrap();
            assert!(checked.insert(installed.oid));
            for adjacent in group.order.windows(2) {
                let left = &values[adjacent[0]];
                let right = &values[adjacent[1]];
                let order = crate::expr::compare_typed_values_with_catalog_and_collation(
                    left,
                    right,
                    installed.oid,
                    &ProductionControl::uncontrolled(),
                    None,
                )
                .unwrap();
                if order != Ordering::Less {
                    differences.push(format!("{name}: {left:?} {order:?} {right:?}"));
                    break;
                }
            }
        }
    }
    assert_eq!(checked.len(), 870);
    assert!(
        differences.is_empty(),
        "{} locale orders differed, first differences {:#?}",
        differences.len(),
        differences.iter().take(12).collect::<Vec<_>>()
    );
}

#[test]
fn controlled_unicode_matches_postgresql_root_order() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!("postgresql.json")).unwrap();
    let values = fixture["values"].as_array().unwrap();
    let budget = uqa_core::memory::MemoryBudget::new(1024 * 1024);
    let original = uqa_core::CancellationToken::new();
    let invoking = uqa_core::CancellationToken::new();
    let control = ProductionControl::new(&budget, &original, &invoking);
    let mut differences = Vec::new();
    for (i, left) in values.iter().enumerate() {
        for (j, right) in values.iter().enumerate() {
            let left = left.as_str().unwrap();
            let right = right.as_str().unwrap();
            let expected = fixture["orders"][i][j].as_i64().unwrap().cmp(&0);
            let actual = compare_unicode_with_control(left, right, &control).unwrap();
            if actual != expected {
                differences.push(format!("{left:?}, {right:?}: {actual:?} != {expected:?}"));
            }
            assert_eq!(budget.used(), 0);
        }
    }
    assert!(
        differences.is_empty(),
        "{} differences: {:?}",
        differences.len(),
        differences.iter().take(20).collect::<Vec<_>>()
    );
}

#[test]
fn unicode_comparison_admits_scratch_and_releases_every_lease() {
    for locale in ["und", "vi"] {
        verify_comparison_controls(locale);
    }
}

fn verify_comparison_controls(locale: &str) {
    use uqa_core::{memory::MemoryBudget, CancellationToken};
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let text = format!("a{}", "\u{301}\u{323}".repeat(512));
    let other = format!("a{}", "\u{323}\u{301}".repeat(512));
    let budget = MemoryBudget::new(256 * 1024);
    let control = ProductionControl::new(&budget, &original, &invoking);
    let expected = Ordering::Less;
    assert_eq!(
        compare_icu_with_control(&text, &other, locale, &control).unwrap(),
        expected
    );
    assert!(budget.peak() > 0);
    assert_eq!(budget.used(), 0);
    let budget = MemoryBudget::new(0);
    let control = ProductionControl::new(&budget, &original, &invoking);
    assert_eq!(
        compare_icu_with_control("B", "a", locale, &control).unwrap(),
        Ordering::Greater
    );
    assert_eq!(
        compare_icu_with_control(&text, &text, locale, &control).unwrap(),
        Ordering::Equal
    );
    assert_eq!(
        compare_icu_with_control(&text, &other, locale, &control)
            .unwrap_err()
            .sqlstate(),
        Some("53200")
    );
    assert_eq!(budget.used(), 0);
    assert_eq!(budget.peak(), 0);
    for original_scope in [true, false] {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        if original_scope {
            original.cancel();
        } else {
            invoking.cancel();
        }
        let control = ProductionControl::new(&budget, &original, &invoking);
        for (left, right) in [("", ""), ("B", "a"), (&text, &other)] {
            assert_eq!(
                compare_icu_with_control(left, right, locale, &control)
                    .unwrap_err()
                    .sqlstate(),
                Some("57014")
            );
        }
    }
}

#[test]
fn unicode_decomposition_observes_both_cancellation_scopes_during_input() {
    use std::cell::Cell;
    use uqa_core::{memory::MemoryBudget, CancellationToken};
    for original_scope in [true, false] {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let budget = MemoryBudget::new(128 * 1024);
        let control = ProductionControl::new(&budget, &original, &invoking);
        let reads = Cell::new(0);
        let input = std::iter::once('a')
            .chain(std::iter::repeat_n('\u{301}', 2048))
            .inspect(|_| {
                reads.set(reads.get() + 1);
                if reads.get() == 64 {
                    if original_scope {
                        original.cancel();
                    } else {
                        invoking.cancel();
                    }
                }
            });
        let tables = tables::LocaleTables::get("und")
            .unwrap()
            .elements()
            .unwrap();
        let mut elements = CollationElements::new(input, control, tables);
        elements.init().unwrap();
        assert_eq!(
            SQLError::from(elements.next().unwrap_err()).sqlstate(),
            Some("57014")
        );
        assert_eq!(reads.get(), 64);
        drop(elements);
        assert!(budget.peak() > 0);
        assert_eq!(budget.used(), 0);
    }
}
#[test]
fn declared_icu_ordering_matches_postgresql() {
    let cases: Vec<(String, String, String, i8)> =
        serde_json::from_str(include_str!("postgresql-declared.json")).unwrap();
    let control = ProductionControl::uncontrolled();
    for (locale, left, right, sign) in cases {
        let expected = sign.cmp(&0);
        assert_eq!(
            DeclaredICU::open(&locale, None, false, &control)
                .unwrap()
                .compare(&left, &right, &control)
                .unwrap(),
            expected,
            "{locale}: {left:?}, {right:?}",
        );
        assert_eq!(
            DeclaredICU::open(&locale, None, true, &control)
                .unwrap()
                .compare(&left, &right, &control)
                .unwrap(),
            expected.then(left.cmp(&right)),
            "{locale}: deterministic ordering",
        );
    }
}

#[test]
fn explicit_rule_settings_match_postgresql_collator_construction() {
    let control = ProductionControl::uncontrolled();
    for (rules, left, right, expected) in [
        ("[strength 2] # end", "A", "a", Ordering::Greater),
        ("[caseFirst upper]", "A", "a", Ordering::Less),
        ("[numericOrdering on]", "2", "10", Ordering::Less),
        (
            "\u{200e}[caseFirst\u{200f}upper]\u{200e}",
            "A",
            "a",
            Ordering::Less,
        ),
        ("@[caseFirst upper]", "côte", "coté", Ordering::Less),
        (
            "! # unused until line separator\u{2028}[caseFirst upper]",
            "A",
            "a",
            Ordering::Less,
        ),
        ("!", "côte", "coté", Ordering::Greater),
    ] {
        assert_eq!(
            DeclaredICU::open("und-u-ks-level1", Some(rules), false, &control)
                .unwrap()
                .compare(left, right, &control)
                .unwrap(),
            expected,
            "{rules}",
        );
    }
    for rules in [
        "[caseFirst\u{00a0}upper]",
        "\u{00a0}[caseFirst upper]",
        "[caseFirst\u{202f}upper]",
        "[caseFirst#\nupper]",
    ] {
        let error = DeclaredICU::open("und", Some(rules), false, &control)
            .err()
            .unwrap();
        assert_eq!(error.sqlstate(), Some("22023"), "{rules:?}");
    }
}
