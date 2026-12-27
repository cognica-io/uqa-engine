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
