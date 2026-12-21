//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};

fn text(value: &str) -> Value {
    Value::Str(value.into())
}
fn numeric(value: &str) -> Value {
    Value::Decimal(DecimalValue::parse(value).unwrap())
}

fn controlled_result_cases() -> [(&'static str, Vec<Value>, Value); 21] {
    [
        (
            "lpad",
            vec![text("é"), Value::Int(4), text("界ø")],
            text("界ø界é"),
        ),
        ("rpad", vec![text("éab"), Value::Int(2)], text("éa")),
        ("lpad", vec![text("é"), Value::Int(4), text("")], text("é")),
        ("repeat", vec![text("é"), Value::Int(3)], text("ééé")),
        (
            "translate",
            vec![text("aéaø"), text("aéa"), text("界")],
            text("界界ø"),
        ),
        (
            "overlay",
            vec![text("aéøz"), text("界"), Value::Int(2), Value::Int(2)],
            text("a界z"),
        ),
        (
            "overlay",
            vec![text("ab"), text("é"), Value::Int(9)],
            text("abé"),
        ),
        (
            "split_part",
            vec![text("a::é::z"), text("::"), Value::Int(-2)],
            text("é"),
        ),
        (
            "split_part",
            vec![text("a"), text(""), Value::Int(-1)],
            text("a"),
        ),
        (
            "split_part",
            vec![text("a"), text("::"), Value::Int(i64::MIN)],
            text(""),
        ),
        (
            "trunc",
            vec![numeric("-129.999"), Value::Int(-1)],
            numeric("-120"),
        ),
        ("trunc", vec![numeric("-12.9")], numeric("-12")),
        ("trunc", vec![numeric("NaN")], numeric("NaN")),
        (
            "log",
            vec![Value::Int(10), Value::Int(100)],
            numeric("2.0000000000000000"),
        ),
        (
            "width_bucket",
            vec![Value::Int(7), Value::Int(10), Value::Int(0), Value::Int(5)],
            Value::Int(2),
        ),
        (
            "crc32",
            vec![Value::Bytes(b"123456789".to_vec())],
            Value::Int(0xcbf4_3926),
        ),
        (
            "crc32c",
            vec![Value::Bytes(b"123456789".to_vec())],
            Value::Int(0xe306_9283),
        ),
        (
            "encode",
            vec![Value::Bytes(vec![0, 255]), text("hex")],
            text("00ff"),
        ),
        (
            "encode",
            vec![Value::Bytes(vec![b'A', 255, b'\n']), text("escape")],
            // `esc_enc` writes a high-bit byte as three octal digits and keeps the line feed.
            text("A\\377\n"),
        ),
        (
            "decode",
            vec![text("61 \t\r\n 62"), text("hex")],
            Value::Bytes(b"ab".to_vec()),
        ),
        (
            "decode",
            vec![text("YWJj"), text("base64")],
            Value::Bytes(b"abc".to_vec()),
        ),
    ]
}

#[test]
fn controlled_math_preserves_unicode_decimal_encoding_split_and_checksum_results() {
    let budget = MemoryBudget::new(1 << 20);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&budget, &original, &invoking);
    for (name, args, expected) in controlled_result_cases() {
        let output = crate::expr::scalar_dispatch::eval_generated_scalar_function(
            name,
            &args,
            &control,
            crate::ast::FunctionBinding::selected_input_collation(None),
        )
        .unwrap();
        assert_eq!(&*output, &expected, "{name}");
        assert_eq!(
            crate::expr::tests::eval_scalar_function(name, &args).unwrap(),
            expected,
            "{name}"
        );
        assert_eq!(budget.used(), output.reserved_bytes(), "{name}");
        drop(output);
        assert_eq!(budget.used(), 0, "{name}");
    }
}

#[test]
fn scalar_null_and_error_precedence_stays_shared_without_admitting_copies() {
    let budget = MemoryBudget::new(0);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&budget, &original, &invoking);
    for name in ["atan2", "log", "trunc"] {
        let output =
            eval_math_functions_with_control(name, &[text("invalid"), Value::Null], &control)
                .unwrap()
                .unwrap();
        assert_eq!(&*output, &Value::Null);
        assert_eq!(output.reserved_bytes(), 0);
    }
    let output = eval_math_functions_with_control("sin", &[Value::Int(0)], &control)
        .unwrap()
        .unwrap();
    assert_eq!(&*output, &Value::Float(0.0));
    assert_eq!(
        super::super::conversion::to_f64_with_control(&Value::Bool(true), &control).unwrap(),
        1.0
    );
    for (name, args) in [
        ("sin", vec![]),
        (
            "width_bucket",
            vec![Value::Null, Value::Int(0), Value::Int(1), Value::Int(1)],
        ),
    ] {
        let ordinary =
            eval_math_functions_with_control(name, &args, &ProductionControl::uncontrolled())
                .unwrap()
                .unwrap_err();
        let error = eval_math_functions_with_control(name, &args, &control)
            .unwrap()
            .unwrap_err();
        assert_eq!(error.to_string(), ordinary.to_string());
    }
    let null_input = [Value::Null, Value::Int(0), Value::Int(1), Value::Int(1)];
    assert_eq!(
        crate::expr::tests::eval_scalar_function("width_bucket", &null_input).unwrap(),
        Value::Null
    );
    assert_eq!(
        *super::super::scalar_dispatch::eval_generated_scalar_function(
            "width_bucket",
            &null_input,
            &control,
            crate::ast::FunctionBinding::selected_input_collation(None),
        )
        .unwrap(),
        Value::Null
    );
    let missing = eval_math_functions_with_control("format", &[text("%s")], &control)
        .unwrap()
        .unwrap_err();
    assert_eq!(missing.sqlstate(), Some("22023"));
    assert_eq!(missing.to_string(), "too few arguments for format()");
    assert_eq!(budget.used(), 0);
    assert!(eval_math_functions_with_control("random", &[], &control).is_none());
    assert_eq!(
        crate::expr::tests::eval_scalar_function(
            "format",
            &[text("%s:%L"), Value::Bool(true), Value::Int(7)]
        )
        .unwrap(),
        text("t:'7'")
    );
    assert_eq!(budget.used(), 0);
}

#[test]
fn format_reads_width_from_borrowed_text_with_a_small_output_allowance() {
    let width = Value::Str(format!("{}0x3", " ".repeat(16 * 1024)));
    let budget = MemoryBudget::new(128);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let args = [text("%*s"), width, text("x")];
    let expected = text("  x");
    let allocations = allocation_counter::measure(|| {
        let result = eval_math_functions_with_control("format", &args, &control)
            .unwrap()
            .unwrap();
        assert_eq!(*result, expected);
    });
    assert!(allocations.bytes_max < 1024, "{allocations:?}");
    assert_eq!(budget.used(), 0);
}

#[test]
fn format_only_requests_type_output_for_consumed_arguments() {
    use crate::ast::{FunctionBinding, FunctionValueBinding};
    use crate::catalog::builtin_routines::TextOutputFunction;

    let control = ProductionControl::uncontrolled();
    let text_oid = u32::try_from(crate::catalog::type_metadata::pg_type_oid(
        &crate::ColumnType::Text,
    ))
    .unwrap();
    let mut binding = FunctionBinding::builtin_by_name(TextOutputFunction::Format.name(), None);
    binding.value_binding = Some(Box::new(FunctionValueBinding::OutputTypes(vec![
        text_oid,
        u32::MAX,
        text_oid,
    ])));
    let evaluate = |pattern: &str| {
        super::super::text_output::evaluate(
            TextOutputFunction::Format,
            &binding,
            &[text(pattern), Value::Int(7), text("visible")],
            None,
            &control,
        )
    };
    assert_eq!(*evaluate("%2$s").unwrap(), text("visible"));
    let error = evaluate("%1$s").unwrap_err();
    assert_eq!(error.sqlstate(), Some("XX000"));
}

#[test]
fn quota_failures_never_become_numeric_fallbacks_or_base64_syntax_errors() {
    for limit in [0, 1, 8, 24, 64, 128] {
        let budget = MemoryBudget::new(limit);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let control = ProductionControl::new(&budget, &original, &invoking);
        for (name, args) in [
            ("repeat", vec![text("x"), Value::Int(4096)]),
            ("lpad", vec![text("é"), Value::Int(4096), text("界")]),
            ("decode", vec![text(&"YQ==".repeat(1024)), text("base64")]),
            (
                "trunc",
                vec![
                    numeric("123456789012345678901234567890.123"),
                    Value::Int(2048),
                ],
            ),
        ] {
            let error = eval_math_functions_with_control(name, &args, &control)
                .unwrap()
                .unwrap_err();
            assert_eq!(error.sqlstate(), Some("53200"), "{name}: {error}");
            assert_eq!(budget.used(), 0, "{name}");
        }
    }
    let budget = MemoryBudget::new(0);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&budget, &original, &invoking);
    let error =
        eval_math_functions_with_control("log", &[Value::Int(10), Value::Int(100)], &control)
            .unwrap()
            .unwrap_err();
    assert_eq!(error.sqlstate(), Some("53200"));
    let error =
        super::super::conversion::to_f64_with_control(&numeric("12.5"), &control).unwrap_err();
    assert_eq!(error.sqlstate(), Some("53200"));
    assert_eq!(budget.used(), 0);
}

#[test]
fn both_cancellation_scopes_stop_numeric_and_text_production() {
    for cancel_original in [false, true] {
        let budget = MemoryBudget::new(4096);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        if cancel_original {
            original.cancel();
        } else {
            invoking.cancel();
        }
        let control = ProductionControl::new(&budget, &original, &invoking);
        for (name, args) in [
            ("sin", vec![numeric("0")]),
            ("repeat", vec![text("x"), Value::Int(256)]),
            ("decode", vec![text("YQ=="), text("base64")]),
            ("crc32", vec![Value::Bytes(vec![0; 4096])]),
        ] {
            let error = eval_math_functions_with_control(name, &args, &control)
                .unwrap()
                .unwrap_err();
            assert_eq!(error.sqlstate(), Some("57014"));
            assert_eq!(budget.used(), 0);
        }
    }
}

#[test]
fn digests_keep_only_binary_output_and_honor_the_invocation_budget() {
    use sha2::Digest;
    let bytes = (0..=u8::MAX).cycle().take(8193).collect::<Vec<_>>();
    let args = [Value::Bytes(bytes.clone())];
    for (name, expected) in [
        ("sha224", sha2::Sha224::digest(&bytes).to_vec()),
        ("sha256", sha2::Sha256::digest(&bytes).to_vec()),
        ("sha384", sha2::Sha384::digest(&bytes).to_vec()),
        ("sha512", sha2::Sha512::digest(&bytes).to_vec()),
    ] {
        let token = CancellationToken::new();
        let budget = MemoryBudget::new(expected.len());
        let control = ProductionControl::new(&budget, &token, &token);
        let result = eval_math_functions_with_control(name, &args, &control)
            .unwrap()
            .unwrap();
        assert_eq!(result.reserved_bytes(), expected.len());
        assert_eq!(*result, Value::Bytes(expected));
        assert_eq!(
            eval_math_functions_with_control(name, &args, &control)
                .unwrap()
                .unwrap_err()
                .sqlstate(),
            Some("53200")
        );
        drop(result);
        assert_eq!(budget.used(), 0);
        token.cancel();
        assert_eq!(
            eval_math_functions_with_control(name, &args, &control)
                .unwrap()
                .unwrap_err()
                .sqlstate(),
            Some("57014")
        );
    }
}

#[test]
fn controlled_scale_results_preserve_numeric_output_and_special_values() {
    let budget = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let args = [numeric("-9.5100")];
    for (name, expected) in [
        ("scale", Value::Int(4)),
        ("min_scale", Value::Int(2)),
        ("trim_scale", numeric("-9.51")),
    ] {
        let result = eval_math_functions_with_control(name, &args, &control)
            .unwrap()
            .unwrap();
        assert_eq!(*result, expected);
        assert_eq!(result.reserved_bytes(), budget.used());
        if let Value::Decimal(number) = &*result {
            assert_eq!(number.to_sql_string(), "-9.51");
        }
        drop(result);
        assert_eq!(budget.used(), 0);
        let special = eval_math_functions_with_control(name, &[numeric("NaN")], &control)
            .unwrap()
            .unwrap();
        match &*special {
            Value::Null => assert_ne!(name, "trim_scale"),
            Value::Decimal(number) => assert!(name == "trim_scale" && number.is_nan()),
            other => panic!("unexpected {name} result {other:?}"),
        }
    }
}
