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

impl<S: AsRef<str>> CollationDefinition<S> {
    pub fn as_borrowed(&self) -> CollationDefinition<&str> {
        let locale = match &self.locale {
            CollationLocale::DatabaseDefault => CollationLocale::DatabaseDefault,
            CollationLocale::Builtin(locale) => CollationLocale::Builtin(locale.as_ref()),
            CollationLocale::Libc { collate, ctype } => CollationLocale::Libc {
                collate: collate.as_ref(),
                ctype: ctype.as_ref(),
            },
            CollationLocale::Icu { locale, rules } => CollationLocale::Icu {
                locale: locale.as_ref(),
                rules: rules.as_ref().map(AsRef::as_ref),
            },
        };
        CollationDefinition {
            locale,
            deterministic: self.deterministic,
            encoding: self.encoding,
            version: self.version.as_ref().map(AsRef::as_ref),
        }
    }
}
