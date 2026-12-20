//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable unary scalar operations selected by their `PostgreSQL` procedure identity.

use super::BuiltinRoutineCatalogEntry;
use crate::ast::FunctionBinding;

macro_rules! unary_routines {
    ($($kind:ident => ($oid:literal, $name:literal, $input:literal, $output:literal, $leakproof:literal, $source:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum UnaryFunction { $($kind),+ }

        impl UnaryFunction {
            pub(crate) const fn entry(self) -> BuiltinRoutineCatalogEntry {
                match self {
                    $(Self::$kind => BuiltinRoutineCatalogEntry {
                        source: $source,
                        ..super::strict_scalar($oid, $name, &[$input], $output, "i", $leakproof)
                    }),+
                }
            }

            fn by_oid(oid: i64) -> Option<Self> {
                match oid {
                    $($oid => Some(Self::$kind),)+
                    _ => None,
                }
            }

            pub(crate) fn lookup(name: &str) -> Option<Self> {
                super::lookup_catalog_name(name, |local| match local {
                    $($name => Some(Self::$kind),)+
                    _ => None,
                })
            }
        }

        pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[$(UnaryFunction::$kind.entry()),+];
    };
}

unary_routines! {
    CRC32 => (6364, "crc32", 17, 20, true, "crc32_bytea"),
    CRC32C => (6365, "crc32c", 17, 20, true, "crc32c_bytea"),
    SHA224 => (3419, "sha224", 17, 17, true, "sha224_bytea"),
    SHA256 => (3420, "sha256", 17, 17, true, "sha256_bytea"),
    SHA384 => (3421, "sha384", 17, 17, true, "sha384_bytea"),
    SHA512 => (3422, "sha512", 17, 17, true, "sha512_bytea"),
    Scale => (3281, "scale", 1700, 23, false, "numeric_scale"),
    MinScale => (5042, "min_scale", 1700, 23, false, "numeric_min_scale"),
    TrimScale => (5043, "trim_scale", 1700, 1700, false, "numeric_trim_scale"),
}

impl UnaryFunction {
    pub(crate) fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        super::identities::operation_for_call(name, binding, Self::by_oid, Self::lookup)
    }
}
