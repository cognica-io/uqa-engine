//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Collations installed by initdb from the pinned ICU data, with the SQL bootstrap collations.

use super::{CollationDefinition, CollationLocale, BUILTIN_COLLATIONS};
use std::sync::LazyLock;

#[derive(Clone, Copy)]
pub struct SystemCollation {
    pub oid: u32,
    pub name: &'static str,
    pub definition: CollationDefinition<&'static str>,
    pub actual_version: Option<&'static str>,
}

struct InstalledICU {
    entry: SystemCollation,
    sort_locale: &'static str,
}

static ICU: LazyLock<Vec<InstalledICU>> = LazyLock::new(|| {
    include_str!("pg18_icu_locales.tsv")
        .lines()
        .map(|line| {
            let mut fields = line.split('\t');
            let oid = fields
                .next()
                .expect("collation OID")
                .parse()
                .expect("numeric collation OID");
            let name = fields.next().expect("catalog name");
            let locale = fields.next().expect("ICU locale");
            let version = fields.next().expect("ICU collation version");
            let sort_locale = fields.next().expect("ICU sort data locale");
            assert!(fields.next().is_none(), "unexpected ICU catalog field");
            let entry = SystemCollation {
                oid,
                name,
                definition: CollationDefinition {
                    locale: CollationLocale::ICU {
                        locale,
                        rules: None,
                    },
                    deterministic: true,
                    encoding: -1,
                    version: Some(version),
                },
                actual_version: Some(version),
            };
            InstalledICU { entry, sort_locale }
        })
        .collect()
});

impl super::BuiltinCollation {
    pub(super) fn catalog_entry(&self) -> SystemCollation {
        SystemCollation {
            oid: self.oid,
            name: self.name,
            definition: self.definition,
            actual_version: self.actual_version(),
        }
    }
}

pub fn system_collations() -> impl Iterator<Item = SystemCollation> {
    BUILTIN_COLLATIONS
        .iter()
        .map(super::BuiltinCollation::catalog_entry)
        .chain(ICU.iter().map(|installed| installed.entry))
}

pub fn system_collation(oid: i64) -> Option<SystemCollation> {
    if let Some(fixed) = super::builtin_collation(oid) {
        return Some(fixed.catalog_entry());
    }
    installed_icu(u32::try_from(oid).ok()?)
}

pub(super) fn installed_icu(oid: u32) -> Option<SystemCollation> {
    let index = ICU
        .binary_search_by_key(&oid, |installed| installed.entry.oid)
        .ok()?;
    Some(ICU[index].entry)
}

pub fn system_collation_named(name: &str) -> Option<SystemCollation> {
    if let Some(fixed) = BUILTIN_COLLATIONS.iter().find(|entry| entry.name == name) {
        return Some(fixed.catalog_entry());
    }
    let locale = name.strip_suffix("-x-icu")?;
    installed_entry_for_locale(locale)
}

pub(super) fn installed_entry_for_locale(locale: &str) -> Option<SystemCollation> {
    installed_by_locale(locale).map(|entry| entry.entry)
}

pub(crate) fn installed_icu_sort_locale(locale: &str) -> Option<&'static str> {
    installed_by_locale(locale).map(|installed| installed.sort_locale)
}

fn installed_by_locale(locale: &str) -> Option<&'static InstalledICU> {
    // initdb visits the root first, then the remaining locale identifiers in byte order.
    let (root, rest) = ICU.split_first()?;
    if locale == "und" {
        return Some(root);
    }
    let position = rest
        .binary_search_by_key(&locale, |installed| {
            match installed.entry.definition.locale {
                CollationLocale::ICU { locale, .. } => locale,
                _ => unreachable!("imported ICU locale"),
            }
        })
        .ok()?;
    Some(&rest[position])
}
