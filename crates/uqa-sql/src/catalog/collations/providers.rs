//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{icu_locale, libc, CollationDefinition, CollationLocale, BUILTIN_PROVIDER_VERSION};
use crate::{SQLError, SQLNotice};
use std::borrow::Cow;
use uqa_core::memory::{Produced, ProductionControl};

/// An operator's input collation and the statement catalog that owns its definition.
#[derive(Clone, Copy)]
pub struct InputCollation<'a> {
    pub(crate) oid: u32,
    pub(crate) catalog: Option<&'a dyn crate::expr::SQLValueCatalog>,
}

impl<'a> InputCollation<'a> {
    #[must_use]
    pub const fn new(oid: u32, catalog: Option<&'a dyn crate::expr::SQLValueCatalog>) -> Self {
        Self { oid, catalog }
    }

    /// Whether distinct byte strings remain distinct under this collation's equality.
    pub fn is_deterministic(self, operation: &str) -> Result<bool, SQLError> {
        self.with_definition(operation, |definition| Ok(definition.deterministic))
    }

    /// Bytes identifying a text equality class. A deterministic collation borrows the input and an ICU key retains its statement memory while in use.
    pub fn equality_bytes<'text>(
        self,
        operation: &str,
        text: &'text str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Cow<'text, [u8]>>, SQLError> {
        control.check()?;
        self.with_definition(operation, |definition| {
            let (bytes, memory) = match definition.comparison(true, control)? {
                StringComparison::ICU(locale) => {
                    let (key, memory) = locale.sort_key(text, control)?.into_parts();
                    (Cow::Owned(key), memory)
                }
                StringComparison::Bytes | StringComparison::Libc(_) => {
                    (Cow::Borrowed(text.as_bytes()), control.empty_reservation())
                }
            };
            Ok(control.finish(bytes, memory)?)
        })
    }

    /// Keep the snapshot alive while the operator borrows its provider strings. Strict operators resolve their collation after checking their arguments.
    pub(crate) fn with_definition<T>(
        self,
        operation: &str,
        f: impl FnOnce(CollationDefinition<&str>) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        self.with_entry(operation, |row| f(row.definition))
    }

    pub(crate) fn with_entry<T>(
        self,
        operation: &str,
        f: impl FnOnce(super::registry::CollationRef<'_>) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let oid = self.oid;
        if oid == 0 {
            return Err(super::indeterminate_error(operation));
        }
        if let Some(fixed) = super::builtin_collation(i64::from(oid)) {
            return f(fixed.catalog_entry().into());
        }
        let missing = || super::missing_error(oid);
        if let Some(snapshot) = self
            .catalog
            .and_then(crate::expr::SQLValueCatalog::value_collations)
        {
            return f(snapshot.collation(oid).ok_or_else(missing)?);
        }
        f(super::system_collation(i64::from(oid))
            .ok_or_else(missing)?
            .into())
    }
}

impl From<u32> for InputCollation<'_> {
    fn from(oid: u32) -> Self {
        Self::new(oid, None)
    }
}

/// Provider state shared by the comparisons of one SQL operation.
pub(crate) enum StringComparison {
    Bytes,
    Libc(libc::LibcLocale),
    ICU(crate::expr::DeclaredICU),
}

impl StringComparison {
    pub(crate) fn compare(
        &self,
        left: &str,
        right: &str,
        control: &ProductionControl<'_>,
    ) -> Result<std::cmp::Ordering, SQLError> {
        match self {
            Self::ICU(locale) => return locale.compare(left, right, control),
            Self::Libc(locale) => {
                let order = locale.compare(left, right, control)?;
                if !order.is_eq() {
                    return Ok(order);
                }
            }
            Self::Bytes => {}
        }
        Ok(uqa_core::compare_bytes_with_control(
            left.as_bytes(),
            right.as_bytes(),
            control,
        )?)
    }
}

impl CollationDefinition<&str> {
    pub(crate) fn comparison(
        self,
        equality_only: bool,
        control: &ProductionControl<'_>,
    ) -> Result<StringComparison, SQLError> {
        if equality_only && self.deterministic {
            return Ok(StringComparison::Bytes);
        }
        Ok(match self.locale {
            CollationLocale::DatabaseDefault
            | CollationLocale::Builtin(_)
            | CollationLocale::Libc {
                collate: "C" | "POSIX",
                ..
            } => StringComparison::Bytes,
            CollationLocale::Libc { collate, ctype } => {
                StringComparison::Libc(libc::LibcLocale::open(collate, ctype, control)?)
            }
            CollationLocale::ICU { locale, rules } => StringComparison::ICU(
                crate::expr::DeclaredICU::open(locale, rules, self.deterministic, control)?,
            ),
        })
    }
}

impl CollationDefinition<Cow<'_, str>> {
    /// Validate the provider declaration and store the standard locale before the catalog checks the destination name.
    pub fn prepare(
        &mut self,
        notice: &mut dyn FnMut(SQLNotice),
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        match &mut self.locale {
            CollationLocale::ICU { locale, .. } => {
                *locale = Cow::Owned(icu_locale::standard_form(locale, notice, control)?);
            }
            CollationLocale::Libc { collate, ctype } => {
                libc::check_encoding(collate, ctype, control)?;
            }
            _ => {}
        }
        Ok(())
    }
}

impl<S: AsRef<str>> CollationDefinition<S> {
    pub fn actual_version(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<String>, SQLError> {
        control.check()?;
        match &self.locale {
            CollationLocale::DatabaseDefault | CollationLocale::Builtin(_) => {
                Ok(Some(BUILTIN_PROVIDER_VERSION.into()))
            }
            CollationLocale::ICU { locale, .. } => {
                Ok(Some(icu_locale::version(locale.as_ref(), control)?.into()))
            }
            CollationLocale::Libc { collate, .. } => libc::version(collate.as_ref(), control),
        }
    }

    pub fn validate_locale(
        &self,
        identity: &uqa_core::RelationIdentity,
        notice: &mut dyn FnMut(SQLNotice),
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        match &self.locale {
            CollationLocale::Libc { collate, ctype } => {
                libc::LibcLocale::open(collate.as_ref(), ctype.as_ref(), control)?;
            }
            CollationLocale::ICU { locale, rules } => {
                crate::expr::DeclaredICU::open(
                    locale.as_ref(),
                    rules.as_ref().map(AsRef::as_ref),
                    self.deterministic,
                    control,
                )?;
            }
            _ => {}
        }
        if let Some(recorded) = self.version.as_ref().map(AsRef::as_ref) {
            let Some(actual) = self.actual_version(control)? else {
                return Err(SQLError::Routine {
                    sqlstate: "XX000".into(),
                    message: format!(
                        "collation \"{}\" has no actual version, but a version was recorded",
                        identity.name
                    ),
                });
            };
            if recorded != actual {
                notice(SQLNotice::warning(format!("collation \"{}\" has version mismatch", identity.name))
                    .with_detail(format!("The collation in the database was created using version {recorded}, but the operating system provides version {actual}."))
                    .with_hint(format!("Rebuild all objects affected by this collation and run ALTER COLLATION {}.{} REFRESH VERSION, or build PostgreSQL with the right library version.", crate::expr::quote_ident(&identity.schema), crate::expr::quote_ident(&identity.name))));
            }
        }
        Ok(())
    }
}
