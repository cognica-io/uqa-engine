//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

/// Character classification and case mapping of an installed collation, as `PostgreSQL` derives them from the collation's provider and locale (`pg_locale_t`). The database default is UQA's builtin `PG_UNICODE_FAST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollationCtype<'a> {
    /// `ctype_is_c`: libc `C` and `POSIX` and builtin `C` (`ucs_basic`) classify and map only ASCII letters.
    ASCII,
    /// Builtin `C.UTF-8` (`pg_c_utf8`): Unicode properties with POSIX-compatible digits and simple case mappings.
    UnicodeSimple,
    /// Builtin `PG_UNICODE_FAST` (`pg_unicode_fast` and the database default): Unicode properties with full case mappings, including conditional special casing.
    UnicodeFull,
    /// ICU root locale `und` (`unicode`): ICU case mappings and word boundaries.
    ICURoot,
    /// An ICU language with locale-sensitive case mappings.
    ICULocale(&'a str),
    /// A system locale using the platform's wide character functions.
    Libc { collate: &'a str, ctype: &'a str },
}

pub type BuiltinCollationCtype = CollationCtype<'static>;

impl<'a> super::CollationLocale<&'a str> {
    pub(crate) fn ctype(self) -> Result<CollationCtype<'a>, crate::SQLError> {
        Ok(match self {
            Self::DatabaseDefault => return crate::catalog::databases::LOCALE.ctype(),
            Self::Builtin(super::PG_UNICODE_FAST) => CollationCtype::UnicodeFull,
            Self::Builtin("C")
            | Self::Libc {
                ctype: "C" | "POSIX",
                ..
            } => CollationCtype::ASCII,
            Self::Builtin("C.UTF-8") => CollationCtype::UnicodeSimple,
            Self::Builtin(name) => {
                return Err(crate::SQLError::Internal(format!(
                    "unknown builtin locale {name}"
                )))
            }
            Self::ICU { locale: "und", .. } => CollationCtype::ICURoot,
            Self::ICU { locale, .. } => CollationCtype::ICULocale(locale),
            Self::Libc { collate, ctype } => CollationCtype::Libc { collate, ctype },
        })
    }
}
