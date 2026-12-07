//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn retained_type_names_equal_fresh_parses() {
    for spelling in [
        "integer",
        "pg_catalog.\"numeric\"",
        "public.\"Mixed Case\"[]",
        "character varying(25)",
        "int4 array",
        "timestamp(3) with time zone[][]",
        "   ",
        "setof integer",
    ] {
        let fresh =
            parse_regtype_name_text_with_control(spelling, &ProductionControl::uncontrolled())
                .unwrap();
        assert_eq!(
            parse_regtype_name(spelling).unwrap().as_ref(),
            fresh.as_deref(),
            "{spelling:?}"
        );
        assert_eq!(
            parse_regtype_name(spelling).unwrap().as_ref(),
            fresh.as_deref(),
            "{spelling:?}"
        );
    }
    assert!(parse_regtype_name("integer(").is_err());
}

#[test]
fn cached_type_syntax_preserves_parser_notices_and_lexical_settings() {
    use crate::parser::{with_settings, without_notices, ParserSettings};
    let spelling = format!("\"{}\"", "long_identifier".repeat(8));
    let ordinary =
        parse_regtype_name_with_control(&spelling, &ProductionControl::uncontrolled()).unwrap();
    for _ in 0..2 {
        let (parsed, metadata) =
            with_settings(ParserSettings::default(), || parse_regtype_name(&spelling));
        assert_eq!(parsed.unwrap().as_ref(), ordinary.as_deref());
        assert!(metadata
            .notices
            .iter()
            .any(|notice| notice.sqlstate == "42622"));
    }
    // User-defined type modifiers accept string expressions under the caller's lexical settings.
    let modifier = r"public.custom_type(U&'d\0061t')";
    for standard in [true, false, true] {
        let settings = ParserSettings {
            standard_conforming_strings: standard,
            ..ParserSettings::default()
        };
        let (actual, _) = with_settings(settings, || {
            without_notices(|| parse_regtype_name(modifier))
        });
        if standard {
            assert!(actual.unwrap().unwrap().has_type_modifiers);
        } else {
            assert_eq!(actual.unwrap_err().sqlstate(), Some("0A000"));
        }
    }
}

#[test]
fn retained_type_names_stay_bounded() {
    for index in 0..=RETAINED_TYPE_NAMES {
        parse_regtype_name(&format!("bounded_type_{index}")).unwrap();
    }
    assert!(PARSED_TYPE_NAMES.read().unwrap().len() <= RETAINED_TYPE_NAMES);
}

mod production;
