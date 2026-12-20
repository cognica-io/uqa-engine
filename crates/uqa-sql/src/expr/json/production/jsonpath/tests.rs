//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};

fn jsonb(s: &str) -> Value {
    Value::JsonB(s.to_owned())
}
fn text(s: &str) -> Value {
    Value::Str(s.to_owned())
}

#[test]
fn canonical_paths_round_trip_through_the_parser() {
    let control = ProductionControl::uncontrolled();
    for (source, output) in [
        (r#"lax $.a."x.y""#, r#"$."a"."x.y""#),
        (
            "strict $.a[*] ? (@ >= $min && @ < $max)",
            r#"strict $."a"[*]?(@ >= $"min" && @ < $"max")"#,
        ),
        ("$.x <> null", r#"($."x" != null)"#),
        ("$.x[2,4 to last]", r#"$."x"[2,4 to last]"#),
        ("exists($.x)", r#"exists ($."x")"#),
        ("($ == true) is unknown", "($ == true) is unknown"),
        (
            "($ == 1 || $ == 2) && $ == 3",
            "(($ == 1 || $ == 2) && $ == 3)",
        ),
        ("$[last-1]", "$[last - 1]"),
    ] {
        let value = cast_path(&text(source), &control).unwrap();
        assert_eq!(*value, text(output));
        assert_eq!(*cast_path(&value, &control).unwrap(), *value);
    }
}

#[test]
fn predicates_preserve_three_valued_logic_and_select_by_item() {
    let control = ProductionControl::uncontrolled();
    for (source, path, expected) in [
        ("[1,2]", "$[*] == 3", "[false]"),
        (r#"[1,"b"]"#, "strict $[*] == 1", "[null]"),
        (r#"[1,"b"]"#, "$[*] == 1", "[true]"),
        ("[1,2]", "strict $[0,3]", "[1]"),
        ("[1,2,3]", "$[last,0 to last-1]", "[3, 1, 2]"),
        (
            r#"[{"a":[1,2]},{"a":[3]}]"#,
            "$[*]?(exists(@.a[*]?(@ > 2))).a[*]",
            "[3]",
        ),
        (r#"{"a":[1,2,3]}"#, "$.a[*]?(@ >= $min && @ < $max)", "[2]"),
        ("[1,2]", "$[*]?(!(@ == 1))", "[2]"),
    ] {
        let args = [
            jsonb(source),
            text(path),
            jsonb(r#"{"min":2,"max":3}"#),
            Value::Bool(true),
        ];
        let actual = positional(Operation::QueryArray, false, &args, &control).unwrap();
        assert_eq!(*actual, jsonb(expected), "{path}");
    }
}

#[test]
fn silent_structural_errors_do_not_mask_admission_cancellation_or_variables() {
    let args = [
        jsonb("[1,2,3]"),
        text("strict $[8]"),
        jsonb("{}"),
        Value::Bool(true),
    ];
    for cancel in [false, true] {
        let memory = MemoryBudget::new(1);
        let token = CancellationToken::new();
        if cancel {
            token.cancel();
        }
        let control = ProductionControl::new(&memory, &token, &token);
        let error = positional(Operation::Exists, false, &args, &control).unwrap_err();
        assert_eq!(
            error.sqlstate(),
            Some(if cancel { "57014" } else { "53200" })
        );
        assert_eq!(memory.used(), 0);
    }
    let memory = MemoryBudget::new(1024 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    assert_eq!(
        *positional(Operation::Exists, false, &args, &control).unwrap(),
        Value::Null
    );
    for (path, state) in [("$n", "42704"), ("$[", "42601"), ("@", "42601")] {
        let args = [jsonb("{}"), text(path), jsonb("{}"), Value::Bool(true)];
        let result = positional(Operation::Match, false, &args, &control).unwrap_err();
        assert_eq!(result.sqlstate(), Some(state));
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn path_query_retains_owned_jsonb_rows_until_the_consumer_releases_them() {
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(1024 * 1024);
    let control = ProductionControl::new(&memory, &token, &token);
    let function = crate::catalog::builtin_routines::json::PATH_QUERY;
    let args = [(None, jsonb(r#"[null,2.0,{"k":1}]"#)), (None, text("$[*]"))];
    let mut rows = json_function_rows(function, None, &args, &control).unwrap();
    let first = rows.next().unwrap();
    drop(rows);
    assert_eq!(first[0], jsonb("null"));
    assert_eq!(first.reserved_bytes(), memory.used());
    drop(first);
    assert_eq!(memory.used(), 0);
}

// PostgreSQL 18.4 pg_constraint.conbin, with the outer varlena header removed.
#[test]
fn path_constants_use_the_catalog_item_layout() {
    let control = ProductionControl::uncontrolled();
    let constants = [
        ("$", "010000801b00000000000000"),
        (
            "strict $.a[*]?(@ >= $min && @ < $max)",
            concat!(
                "010000001b00000008000000190000000e000000010000006100150006000000",
                "1d000000000000000c000000040000000000000010000000380000000d000000",
                "0000000010000000180000001a000000000000001c0000000000000003000000",
                "6d696e000a0000000000000010000000180000001a000000000000001c000000",
                "00000000030000006d617800",
            ),
        ),
        (
            "$.a[-2,last-1 to last,0,last+2]",
            concat!(
                "010000801b00000008000000190000000e000000010000006100170000000000",
                "040000002a000000000000003a000000620000006a0000000000000078000000",
                "0000000002000000000000002000000000a002000f0000000000000010000000",
                "1800000028000000000000000200000000000000200000000080010028000000",
                "0000000002000000000000001800000000800e00000000000e00000016000000",
                "280000000000000002000000000000002000000000800200",
            ),
        ),
        (
            "$.x ? (@ == true || @ != null)",
            concat!(
                "010000801b00000008000000190000000e0000000100000078001d0000000000",
                "0a00000005000000000000001000000031000000080000000000000010000000",
                "180000001a00000000000000030000000000000001090000000000000f000000",
                "170000001a000000000000000000000000000000",
            ),
        ),
        (
            "$.x ? (@ starts with \"세\")",
            concat!(
                "010000801b00000008000000190000000e0000000100000078001d0000000000",
                "0a000000290000000000000010000000180000001a0000000000000001000000",
                "0000000003000000ec84b800",
            ),
        ),
        (
            "exists($.*)",
            "010000801e000000000000000c0000001b000000080000001600000000000000",
        ),
        (
            "!(exists($.b))",
            concat!(
                "0100008006000000000000000c0000001e000000000000000c0000001b000000",
                "080000001900000000000000010000006200",
            ),
        ),
        (
            "($.a == 1.20) is unknown",
            concat!(
                "0100008007000000000000000c00000008000000000000001000000026000000",
                "1b00000008000000190000000000000001000000610002000000000028000000",
                "00810100d007",
            ),
        ),
        ("\"a\"", "010000800100000000000000010000006100"),
        ("1.25", "0100008002000000000000002800000000810100c409"),
        ("true", "01000080030000000000000001"),
        ("null", "010000800000000000000000"),
    ];
    for (source, hex) in constants {
        let bytes = datum::encode(source, &control).unwrap();
        let reference = hex
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(bytes.as_slice(), reference, "{source}");
        let decoded = datum::decode(&reference, &control).unwrap();
        assert_eq!(
            decoded.as_str(),
            grammar::parse(source, &control)
                .unwrap()
                .output(&control)
                .unwrap()
                .as_str(),
            "{source}"
        );
        for n in 0..reference.len() {
            assert!(
                datum::decode(&reference[..n], &control).is_err(),
                "{source} byte {n}"
            );
        }
        let mut trailing = reference;
        trailing.push(0);
        assert!(datum::decode(&trailing, &control).is_err());
    }
}

#[test]
fn path_constants_reject_invalid_versions_links_and_padding() {
    let control = ProductionControl::uncontrolled();
    let bytes = datum::encode("exists($.a)", &control).unwrap();
    for (position, value) in [
        (0, 2),
        (4, 255),
        (5, 1),
        (8, 4),
        (12, 0),
        (12, 4),
        (12, 255),
        (20, 9),
    ] {
        let mut malformed = bytes.to_vec();
        malformed[position] = value;
        assert!(
            datum::decode(&malformed, &control).is_err(),
            "byte {position}"
        );
    }
}
