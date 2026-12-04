//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::ast::{CollationStmt, Statement};

fn options(input: &str) -> Vec<CollationOption> {
    let [Statement::Collation(CollationStmt::Create { options, .. })] =
        &mut crate::compile(&format!("CREATE COLLATION sample {input}")).unwrap()[..]
    else {
        panic!("expected a single collation declaration");
    };
    std::mem::take(options)
}

#[test]
fn invalid_declaration_options_keep_postgresql_error_precedence() {
    for (attributes, state, message, detail) in [
        (
            "(provider=icu,locale='und',deterministic='0')",
            "42601",
            "deterministic requires a Boolean value",
            None,
        ),
        (
            "(provider=icu,locale='und',deterministic='1')",
            "42601",
            "deterministic requires a Boolean value",
            None,
        ),
        (
            "(provider=bogus,deterministic=2)",
            "42601",
            "deterministic requires a Boolean value",
            None,
        ),
        (
            "(locale='C',lc_ctype='C',bogus=1)",
            "42601",
            "collation attribute \"bogus\" not recognized",
            None,
        ),
        (
            "(locale='C',lc_ctype='C')",
            "42601",
            "conflicting or redundant options",
            Some("LOCALE cannot be specified together with LC_COLLATE or LC_CTYPE."),
        ),
        (
            "(provider=icu,provider=icu)",
            "42601",
            "conflicting or redundant options",
            None,
        ),
        (
            "(locale='C',rules='')",
            "42P17",
            "ICU rules cannot be specified unless locale provider is ICU",
            None,
        ),
        (
            "(provider=builtin,locale='POSIX')",
            "42809",
            "invalid locale name \"POSIX\" for builtin provider",
            None,
        ),
        ("(from=1)", "42601", "argument of from must be a name", None),
        ("(from)", "42601", "from requires a parameter", None),
        (
            "(from=1,provider=libc)",
            "42601",
            "conflicting or redundant options",
            Some("FROM cannot be specified together with any other options."),
        ),
    ] {
        let args = options(attributes);
        let Err(err) = parse(&args, &ProductionControl::uncontrolled()) else {
            panic!("accepted {attributes}")
        };
        assert_eq!(err.sqlstate(), Some(state), "{attributes}");
        assert_eq!(err.to_string(), message, "{attributes}");
        assert_eq!(err.detail(), detail, "{attributes}");
    }
}

#[test]
fn declaration_options_preserve_argument_types_and_provider_defaults() {
    for (attributes, encoding, deterministic, locale) in [
        (
            "(provider=icu,locale='und',deterministic=0)",
            -1,
            false,
            CollationLocale::ICU {
                locale: "und",
                rules: None,
            },
        ),
        (
            "(provider=icu,locale='und',deterministic=1)",
            -1,
            true,
            CollationLocale::ICU {
                locale: "und",
                rules: None,
            },
        ),
        (
            "(provider=builtin,locale='C.UTF8')",
            6,
            true,
            CollationLocale::Builtin("C.UTF-8"),
        ),
        (
            "(provider=builtin,locale='C')",
            -1,
            true,
            CollationLocale::Builtin("C"),
        ),
    ] {
        let args = options(attributes);
        let CollationSource::Define(definition) =
            parse(&args, &ProductionControl::uncontrolled()).unwrap()
        else {
            panic!("expected a provider declaration")
        };
        assert_eq!(definition.encoding, encoding);
        assert_eq!(definition.deterministic, deterministic);
        assert_eq!(definition.as_borrowed().locale, locale);
    }
}
