//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{icu_locale, libc, CollationDefinition, CollationLocale, BUILTIN_PROVIDER_VERSION};
use crate::{SQLError, SQLNotice};
use std::borrow::Cow;
use uqa_core::memory::ProductionControl;

/// Keep the statement's catalog snapshot alive while a consumer reads its locale strings.
pub(crate) fn with_collation<T>(
    oid: u32,
    operation: &str,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    f: impl FnOnce(CollationDefinition<&str>) -> Result<T, SQLError>,
) -> Result<T, SQLError> {
    if oid == 0 {
        return Err(super::indeterminate_error(operation));
    }
    if let Some(fixed) = super::builtin_collation(i64::from(oid)) {
        return f(fixed.definition);
    }
    let missing = || SQLError::Internal(format!("cache lookup failed for collation {oid}"));
    if let Some(snapshot) = catalog.and_then(crate::expr::SQLValueCatalog::value_collations) {
        return f(snapshot.collation(oid).ok_or_else(missing)?.definition);
    }
    f(super::system_collation(i64::from(oid))
        .ok_or_else(missing)?
        .definition)
}

impl CollationDefinition<&str> {
    pub(crate) fn compare(
        self,
        left: &str,
        right: &str,
        equality_only: bool,
        control: &ProductionControl<'_>,
    ) -> Result<std::cmp::Ordering, SQLError> {
        let bytes = || {
            uqa_core::compare_bytes_with_control(left.as_bytes(), right.as_bytes(), control)
                .map_err(SQLError::from)
        };
        if equality_only && self.deterministic {
            return bytes();
        }
        match self.locale {
            CollationLocale::DatabaseDefault | CollationLocale::Builtin(_) => bytes(),
            CollationLocale::Libc {
                collate: "C" | "POSIX",
                ..
            } => bytes(),
            CollationLocale::Libc { collate, ctype } => {
                let order = libc::LibcLocale::open(collate, ctype, control)?
                    .compare(left, right, control)?;
                if order.is_eq() {
                    bytes()
                } else {
                    Ok(order)
                }
            }
            CollationLocale::Icu { locale, rules } => crate::expr::compare_declared_icu(
                left,
                right,
                locale,
                rules,
                self.deterministic,
                control,
            ),
        }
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
            CollationLocale::Icu { locale, .. } => {
                *locale = Cow::Owned(icu_locale::standard_form(locale, notice, control)?);
            }
            CollationLocale::Libc { collate, ctype } => {
                libc::check_encoding(collate, ctype, control)?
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
            CollationLocale::Icu { locale, .. } => {
                Ok(Some(icu_locale::version(locale.as_ref())?.into()))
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
        if let CollationLocale::Libc { collate, ctype } = &self.locale {
            libc::LibcLocale::open(collate.as_ref(), ctype.as_ref(), control)?;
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
