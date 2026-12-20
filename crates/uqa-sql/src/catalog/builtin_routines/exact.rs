//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exact quotients and common divisors share `PostgreSQL`'s declared argument and result widths.

use super::BuiltinRoutineCatalogEntry;
use crate::{ast::FunctionBinding, catalog::operators::OperandType};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExactFunction {
    Divide,
    GCD,
    LCM,
}

#[derive(Clone, Copy)]
pub(crate) struct ExactSignature {
    pub(crate) operation: ExactFunction,
    pub(crate) ty: OperandType,
    pub(crate) entry: BuiltinRoutineCatalogEntry,
}

macro_rules! exact_signatures {
    ($($constant:ident => ($kind:ident, $ty:ident, $oid:literal, $name:literal, $source:literal)),+ $(,)?) => {
        $(
            pub(crate) const $constant: ExactSignature = ExactSignature {
                operation: ExactFunction::$kind,
                ty: OperandType::$ty,
                entry: BuiltinRoutineCatalogEntry {
                    source: $source,
                    ..super::strict_scalar($oid, $name, &[OperandType::$ty as i64; 2], OperandType::$ty as i64, "i", false)
                },
            };
        )+
        const SIGNATURES: &[ExactSignature] = &[$($constant),+];
        pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[$($constant.entry),+];
    }
}

exact_signatures! {
    DIV => (Divide, Numeric, 1973, "div", "numeric_div_trunc"),
    GCD_INT4 => (GCD, Int4, 5044, "gcd", "int4gcd"),
    GCD_INT8 => (GCD, Int8, 5045, "gcd", "int8gcd"),
    GCD_NUMERIC => (GCD, Numeric, 5048, "gcd", "numeric_gcd"),
    LCM_INT4 => (LCM, Int4, 5046, "lcm", "int4lcm"),
    LCM_INT8 => (LCM, Int8, 5047, "lcm", "int8lcm"),
    LCM_NUMERIC => (LCM, Numeric, 5049, "lcm", "numeric_lcm"),
}

impl ExactSignature {
    pub(crate) fn for_call(
        name: &str,
        binding: Option<&FunctionBinding>,
        integral: bool,
    ) -> Option<Self> {
        super::identities::operation_for_call(
            name,
            binding,
            |oid| SIGNATURES.iter().find(|s| s.entry.oid == oid).copied(),
            |name| Self::lookup(name, integral),
        )
    }

    /// Unbound Rust integer arguments have the width of the Value carrier.
    pub(crate) fn lookup(name: &str, integral: bool) -> Option<Self> {
        super::lookup_catalog_name(name, |local| {
            let mut signatures = SIGNATURES.iter().filter(|s| s.entry.name == local);
            if integral {
                if let Some(signature) = signatures.clone().find(|s| s.ty == OperandType::Int8) {
                    return Some(*signature);
                }
            }
            signatures.find(|s| s.ty == OperandType::Numeric).copied()
        })
    }
}
