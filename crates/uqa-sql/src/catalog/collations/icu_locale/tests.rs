//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn declared_icu_names_notices_and_versions_match_postgresql() {
    let control = ProductionControl::uncontrolled();
    for (input, canonical, version_number) in [
        (
            "de_DE@collation=phonebook",
            "de-DE-u-co-phonebk",
            "153.128.46",
        ),
        ("en_US_POSIX", "en-US-u-va-posix", "153.128.46"),
        ("iw_IL", "he-IL", "153.128.46"),
        ("nl_BE.UTF-8", "nl-BE", "153.128"),
        ("und-u-ks-level1", "und-u-ks-level1", "153.128"),
        ("es-u-co-trad", "es-u-co-trad", "153.128.46"),
        ("de-DE-u-co-emoji", "de-DE-u-co-emoji", "153.128.46"),
        ("", "und", "153.128"),
        ("zz-ZZ", "zz-ZZ", "153.128"),
    ] {
        let mut notices = Vec::new();
        let name = standard_form(input, &mut |notice| notices.push(notice), &control).unwrap();
        assert_eq!(name, canonical, "{input}");
        assert_eq!(version(&name, &control).unwrap(), version_number, "{input}");
        if input == "zz-ZZ" {
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].sqlstate, "22023");
            assert_eq!(
                notices[0].message,
                "ICU locale \"zz-ZZ\" has unknown language \"zz\""
            );
            assert_eq!(notices[0].hint.as_deref(), Some(VALIDATION_HINT));
        } else if input != canonical {
            assert_eq!(notices.len(), 1);
            assert_eq!(
                notices[0].message,
                format!("using standard form \"{canonical}\" for ICU locale \"{input}\"")
            );
        } else {
            assert!(notices.is_empty(), "{input}");
        }
    }
}

#[test]
fn installed_collator_versions_agree_with_the_imported_catalog() {
    for entry in crate::catalog::collations::system_collations() {
        if let crate::catalog::collations::CollationLocale::ICU { locale, .. } =
            entry.definition.locale
        {
            assert_eq!(
                Some(version(locale, &ProductionControl::uncontrolled()).unwrap()),
                entry.actual_version,
                "{locale}"
            );
        }
    }
}

#[test]
fn invalid_script_orders_report_the_declared_locale_or_rules() {
    let control = ProductionControl::uncontrolled();
    for locale in [
        "und-u-kr",
        "und-u-kr-grek-grek",
        "und-u-kr-abcdefg",
        "und-u-kr-greek-latin",
        "und-u-kr-others-latn",
    ] {
        let error = standard_form(locale, &mut |_| {}, &control).unwrap_err();
        assert_eq!(error.sqlstate(), Some("22023"));
        assert_eq!(
            error.to_string(),
            format!("could not open collator for locale \"{locale}\": U_ILLEGAL_ARGUMENT_ERROR")
        );
    }
    for (rules, reason) in [
        ("[reorder not_a_script]", "U_INVALID_FORMAT_ERROR"),
        ("[reorder Ω]", "U_INVARIANT_CONVERSION_ERROR"),
        ("[reorder Ω/Latn]", "U_INVALID_FORMAT_ERROR"),
        ("[reorder Hira Kana]", "U_ILLEGAL_ARGUMENT_ERROR"),
        ("[reorder Greek Grek]", "U_ILLEGAL_ARGUMENT_ERROR"),
        ("[reorder others Latn others]", "U_ILLEGAL_ARGUMENT_ERROR"),
    ] {
        let error = crate::expr::DeclaredICU::open("und", Some(rules), false, &control)
            .err()
            .expect("invalid declared rules");
        assert_eq!(error.sqlstate(), Some("22023"));
        assert_eq!(
            error.to_string(),
            format!("could not open collator for locale \"und\" with rules \"{rules}\": {reason}")
        );
    }
}
