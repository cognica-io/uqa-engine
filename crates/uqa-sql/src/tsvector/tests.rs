//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn repeated_lexemes_keep_the_first_sorted_weight_at_the_maximum_position() {
    let control = ProductionControl::uncontrolled();
    for (input, weight) in [("a:16383D a:1 a:16383A", 0), ("a:16383A a:1 a:16383D", 3)] {
        let words = parse(input, &control).unwrap();
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].positions, [(1, 0), (16383, weight)]);
    }
}

#[test]
fn the_256th_distinct_position_keeps_its_postgresql_sorted_weight() {
    let descending = (1..=256)
        .rev()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let input = format!("a:256D,256A,{descending}");
    let words = parse(&input, &ProductionControl::uncontrolled()).unwrap();
    assert_eq!(words[0].positions.len(), 256);
    assert_eq!(words[0].positions.last(), Some(&(256, 3)));
}

#[test]
fn queries_round_trip_normalized_modifiers_and_precedence() {
    let control = ProductionControl::uncontrolled();
    for (input, expected) in [
        ("a:Abad*c | d & !b", "'a':*ABCD | 'd' & !'b'"),
        ("(a | b) <2> (c <-> d)", "( 'a' | 'b' ) <2> ( 'c' <-> 'd' )"),
        ("'O''Reilly' & !!b:*", "'O''Reilly' & !!'b':*"),
    ] {
        let canonical = query::canonical_text(input, &control).unwrap();
        assert_eq!(*canonical, uqa_core::Value::Str(expected.into()));
        assert_eq!(
            *query::canonical_text(expected, &control).unwrap(),
            *canonical
        );
    }
    for (text, state) in [
        ("a b", "42601"),
        ("a |", "42601"),
        ("a <16385> b", "22023"),
        ("!)", "42601"),
    ] {
        assert_eq!(
            query::canonical_text(text, &control)
                .unwrap_err()
                .sqlstate(),
            Some(state)
        );
    }
}

#[test]
fn query_phrases_align_end_positions_and_distinguish_stripped_lexemes() {
    let control = ProductionControl::uncontrolled();
    for (vector, query, hit) in [
        ("a b", "a:A", true),
        ("a b", "!a <-> b", false),
        ("a b", "!(a <-> b)", true),
        ("a:1A aa b:2", "a:*A <-> b", false),
        ("a:1A aa:3B b:2", "a:*A <-> b", true),
        ("a:1A aa:3B b:2", "a:*B <-> b", false),
        ("a:1 b:1", "a <0> b", true),
        ("a:1 b:3 c:4", "(a <2> b) <-> c", true),
        ("a:1 b:3 c:4", "a <2> (b <-> c)", true),
        ("a:1 b:3 c:4", "a <2> (b | (b <-> c))", true),
        ("a:1 b:3 c:5", "(a <2> !c) <2> c", true),
        ("a:1 b:2", "(!a & b) <-> !b", true),
        ("a:1 b:2", "(!a | b) <-> b", false),
        ("", "!a <-> !b", true),
        ("", "", false),
    ] {
        assert_eq!(
            super::query::matches(vector, query, &control).unwrap(),
            hit,
            "{vector} @@ {query}"
        );
    }
}

#[test]
fn document_and_literal_position_limits_are_distinct() {
    use crate::catalog::text_search::{
        definitions::TextSearchDefinitions, SIMPLE_CONFIGURATION_OID,
    };
    let control = ProductionControl::uncontrolled();
    let definitions = TextSearchDefinitions::default();
    let mut notice = |n| panic!("unexpected notice {n:?}");
    let mut normalizer = Normalizer::new(&definitions, SIMPLE_CONFIGURATION_OID, &mut notice);
    for count in 254..=257 {
        let text = "a ".repeat(count);
        let vector = normalizer.vector(&text, &control).unwrap();
        let uqa_core::Value::Str(document) = &*vector else {
            panic!("vector value")
        };
        let explicit = (1..=count)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        for (input, expected) in [
            (document.as_str(), count.min(255)),
            (&format!("a:{explicit}"), count.min(256)),
        ] {
            let parsed = parse(input, &control).unwrap();
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].positions.len(), expected);
            assert_eq!(usize::from(parsed[0].positions.last().unwrap().0), expected);
        }
    }
}

#[test]
fn normalized_distance_keeps_signed_storage_and_literal_validation() {
    use crate::catalog::text_search::{
        definitions::TextSearchDefinitions, SIMPLE_CONFIGURATION_OID,
    };
    let control = ProductionControl::uncontrolled();
    let definitions = TextSearchDefinitions::default();
    let mut notice = |n| panic!("unexpected notice {n:?}");
    let mut normalizer = Normalizer::new(&definitions, SIMPLE_CONFIGURATION_OID, &mut notice);
    let cases = [
        (
            "a <-> (('_' <16384> '_' <16384> '_') | ('_' <-> '_')) <-> b",
            "'a' <-32766> 'b'",
            false,
        ),
        (
            "a <-> (('_' <-> '_') & ('_' <16384> '_' <16384> '_')) <-> b",
            "'a' <-32766> 'b'",
            false,
        ),
        ("a <16384> '_' <1> b", "'a' <16385> 'b'", false),
        ("a <16384> '_' <16383> b", "'a' <32767> 'b'", false),
        ("a <16384> '_' <16384> b", "'a' <-32768> 'b'", false),
        (
            "a <16384> '_' <16384> '_' <16384> '_' <16383> b",
            "'a' <-1> 'b'",
            true,
        ),
        (
            "a <16384> '_' <16384> '_' <16384> '_' <16384> b",
            "'a' <0> 'b'",
            false,
        ),
    ];
    for (sql, expected, hit) in cases {
        let value = normalizer.query(sql, &control).unwrap();
        assert_eq!(*value, uqa_core::Value::Str(expected.into()));
        assert_eq!(
            query::matches("a:2 b:1", expected, &control).unwrap(),
            hit,
            "{sql}"
        );
    }
    for (input, state) in [
        ("a <-1> b", "42601"),
        ("a <-32768> b", "42601"),
        ("a <32767> b", "22023"),
    ] {
        assert_eq!(
            query::canonical_text(input, &control)
                .unwrap_err()
                .sqlstate(),
            Some(state)
        );
    }
}

#[test]
fn sessionless_cast_distinguishes_a_normalized_query_from_its_literal_spelling() {
    let query = uqa_core::Value::Str("'a' <-1> 'b'".into());
    for source in ["tsquery", "pg_catalog.tsquery"] {
        assert_eq!(
            crate::expr::cast_value_from(&query, "tsquery", Some(source)).unwrap(),
            query,
        );
    }
    for source in [None, Some("text"), Some("unknown")] {
        assert_eq!(
            crate::expr::cast_value_from(&query, "tsquery", source)
                .unwrap_err()
                .sqlstate(),
            Some("42601"),
        );
    }
}

#[test]
fn query_word_limit_counts_bytes_and_preserves_the_original_input() {
    let control = ProductionControl::uncontrolled();
    let last = "é".repeat(1023);
    assert_eq!(
        *query::canonical_text(&last, &control).unwrap(),
        uqa_core::Value::Str(format!("'{last}'"))
    );
    for word in ["a".repeat(2047), format!("{last}a"), "é".repeat(1024)] {
        let error = query::canonical_text(&word, &control).unwrap_err();
        assert_eq!(error.sqlstate(), Some("54000"));
        assert_eq!(
            error.to_string(),
            format!(r#"word is too long in tsquery: "{word}""#)
        );
    }
}
