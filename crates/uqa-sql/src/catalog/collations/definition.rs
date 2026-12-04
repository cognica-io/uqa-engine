//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Provider-specific locale settings as stored in `pg_collation`.

use serde::Serialize;

/// Locale data owned by each collation provider. The database default inherits the database's locale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum CollationLocale<S> {
    DatabaseDefault,
    Builtin(S),
    Libc { collate: S, ctype: S },
    Icu { locale: S, rules: Option<S> },
}

impl<S> CollationLocale<S> {
    pub const fn provider_code(&self) -> &'static str {
        match self {
            Self::DatabaseDefault => "d",
            Self::Builtin(_) => "b",
            Self::Libc { .. } => "c",
            Self::Icu { .. } => "i",
        }
    }
}

/// The provider declaration and its recorded version. The version may come from an explicit SQL declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CollationDefinition<S> {
    pub locale: CollationLocale<S>,
    pub deterministic: bool,
    pub encoding: i32,
    pub version: Option<S>,
}

impl CollationDefinition<String> {
    pub(super) fn as_borrowed(&self) -> CollationDefinition<&str> {
        let locale = match &self.locale {
            CollationLocale::DatabaseDefault => CollationLocale::DatabaseDefault,
            CollationLocale::Builtin(locale) => CollationLocale::Builtin(locale.as_str()),
            CollationLocale::Libc { collate, ctype } => CollationLocale::Libc {
                collate: collate.as_str(),
                ctype: ctype.as_str(),
            },
            CollationLocale::Icu { locale, rules } => CollationLocale::Icu {
                locale: locale.as_str(),
                rules: rules.as_deref(),
            },
        };
        CollationDefinition {
            locale,
            deterministic: self.deterministic,
            encoding: self.encoding,
            version: self.version.as_deref(),
        }
    }
}
