//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in collation identities shared by declarations and OID alias input/output.

pub mod creation;
mod ctype;
pub mod declarations;
mod definition;
mod icu_locale;
pub(crate) use icu_locale::{
    collator_error, declared_ordering, script_first_primary, CollationRule, ICUOrdering,
    PositionGroup, ResetPosition, RuleSet,
};
mod keys;
pub use keys::KeyCollations;
mod providers;
pub use providers::InputCollation;
pub(crate) use providers::StringComparison;
pub(crate) mod derivation;
pub mod expression;
#[allow(unsafe_code)]
pub(crate) mod libc;
pub mod registry;
mod selection;
mod system;

pub use ctype::{BuiltinCollationCtype, CollationCtype};
pub use definition::{CollationDefinition, CollationLocale};
pub use selection::CollationSelection;
pub(crate) use system::installed_icu_sort_locale;
pub use system::{system_collation, system_collation_named, system_collations, SystemCollation};

/// `PostgreSQL` reports the operation that first needs a determinate collation.
pub fn indeterminate_error(operation: &str) -> crate::SQLError {
    crate::SQLError::Diagnostic {
        sqlstate: "42P22".into(),
        message: format!("could not determine which collation to use for {operation}"),
        detail: None,
        hint: Some("Use the COLLATE clause to set the collation explicitly.".into()),
    }
}

/// A catalog lookup reached a collation OID that has no definition.
pub fn missing_error(oid: u32) -> crate::SQLError {
    crate::SQLError::Routine {
        sqlstate: "XX000".into(),
        message: format!("cache lookup failed for collation {oid}"),
    }
}

/// The database-default collation's predefined `PostgreSQL` catalog identity.
pub const DEFAULT_COLLATION_OID: i64 = 100;
pub const C_COLLATION_OID: u32 = 950;

pub(crate) const PG_UNICODE_FAST: &str = "PG_UNICODE_FAST";
pub const BUILTIN_PROVIDER_VERSION: &str = "1";
const ICU_ROOT_VERSION: &str = "153.128";

/// A predefined name, its pinned catalog identity and its executable string semantics.
pub struct BuiltinCollation {
    pub name: &'static str,
    pub oid: u32,
    pub definition: CollationDefinition<&'static str>,
    order: BuiltinCollationOrder,
}

impl BuiltinCollation {
    /// Inspect the executing provider. The database default uses the builtin `PG_UNICODE_FAST` locale.
    pub fn actual_version(&self) -> Option<&'static str> {
        match self.definition.locale {
            CollationLocale::DatabaseDefault | CollationLocale::Builtin(_) => {
                Some(BUILTIN_PROVIDER_VERSION)
            }
            CollationLocale::ICU { .. } => Some(ICU_ROOT_VERSION),
            CollationLocale::Libc { .. } => None,
        }
    }

    const fn new(
        name: &'static str,
        oid: u32,
        locale: CollationLocale<&'static str>,
        order: BuiltinCollationOrder,
    ) -> Self {
        // The builtin provider uses UTF-8. The other predefined identities apply to all encodings.
        let (encoding, version) = match locale {
            CollationLocale::Builtin(_) => (6, Some(BUILTIN_PROVIDER_VERSION)),
            CollationLocale::ICU { .. } => (-1, Some(ICU_ROOT_VERSION)),
            CollationLocale::DatabaseDefault | CollationLocale::Libc { .. } => (-1, None),
        };
        Self {
            name,
            oid,
            definition: CollationDefinition {
                locale,
                deterministic: true,
                encoding,
                version,
            },
            order,
        }
    }
}

/// Bootstrap data shared by name resolution, string operations and the catalog projection. The root ICU version is qualified in the SQL collation reference fixture.
pub const BUILTIN_COLLATIONS: &[BuiltinCollation] = &{
    use BuiltinCollation as C;
    use BuiltinCollationOrder::{Bytes, Unicode};
    use CollationLocale::{Builtin, DatabaseDefault, Libc, ICU};
    [
        C::new(
            "default",
            DEFAULT_COLLATION_OID as u32,
            DatabaseDefault,
            Bytes,
        ),
        C::new("pg_c_utf8", 811, Builtin("C.UTF-8"), Bytes),
        C::new(
            "C",
            C_COLLATION_OID,
            Libc {
                collate: "C",
                ctype: "C",
            },
            Bytes,
        ),
        C::new(
            "POSIX",
            951,
            Libc {
                collate: "POSIX",
                ctype: "POSIX",
            },
            Bytes,
        ),
        C::new("ucs_basic", 962, Builtin("C"), Bytes),
        C::new(
            "unicode",
            963,
            ICU {
                locale: "und",
                rules: None,
            },
            Unicode,
        ),
        C::new("pg_unicode_fast", 6411, Builtin(PG_UNICODE_FAST), Bytes),
    ]
};

/// The `pg_collation` OID of a built-in collation name.
#[must_use]
pub fn builtin_collation_oid(name: &str) -> Option<i64> {
    system_collation_named(name).map(|collation| i64::from(collation.oid))
}

pub fn builtin_collation(oid: i64) -> Option<&'static BuiltinCollation> {
    BUILTIN_COLLATIONS
        .iter()
        .find(|collation| i64::from(collation.oid) == oid)
}

/// The name of a built-in collation selected by its catalog OID.
#[must_use]
pub fn builtin_collation_name(oid: i64) -> Option<&'static str> {
    system_collation(oid).map(|collation| collation.name)
}

/// Ordering selected by a deterministic system collation. The database default uses `PG_UNICODE_FAST`. The `unicode` and `und-x-icu` identities select root ICU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinCollationOrder {
    Bytes,
    Unicode,
    /// Ordering whose locale-specific rules are selected by ICU.
    ICULocale(&'static str),
}

/// A noncollatable SQL type uses its physical ordering even when it has a string carrier. A collatable or as-yet-untyped operand retains its selection, including indeterminate OID zero.
pub fn comparison_collation(ty: Option<&crate::ColumnType>, oid: u32) -> Option<u32> {
    if ty.is_some_and(|ty| !crate::schema::composites::type_is_collatable(ty)) {
        None
    } else {
        Some(oid)
    }
}

/// A key needs its selected collation when equality consults a declared provider or a reached text value must report an indeterminate selection.
pub fn equality_key_collation(ty: Option<&crate::ColumnType>, oid: u32) -> Option<u32> {
    comparison_collation(ty, oid).filter(|oid| {
        !system_collation(i64::from(*oid)).is_some_and(|entry| entry.definition.deterministic)
    })
}

pub fn builtin_collation_order(oid: u32) -> Option<BuiltinCollationOrder> {
    if let Some(fixed) = builtin_collation(i64::from(oid)) {
        return Some(fixed.order);
    }
    Some(match installed_icu_locale(oid)? {
        "und" => BuiltinCollationOrder::Unicode,
        locale => BuiltinCollationOrder::ICULocale(locale),
    })
}

/// Character semantics selected by an installed collation OID.
pub fn builtin_collation_ctype(oid: u32) -> Option<BuiltinCollationCtype> {
    system_collation(i64::from(oid))?
        .definition
        .locale
        .ctype()
        .ok()
}

pub(crate) fn installed_icu_locale(oid: u32) -> Option<&'static str> {
    match system::installed_icu(oid)?.definition.locale {
        CollationLocale::ICU { locale, .. } => Some(locale),
        _ => unreachable!("installed ICU locale"),
    }
}
