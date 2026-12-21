//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` Unicode operations and their input contracts.

use super::BuiltinRoutineCatalogEntry;
use crate::{ast::FunctionBinding, catalog::operators::OperandType as Type};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum UnicodeOperation {
    Normalize,
    IsNormalized,
    Assigned,
    Version,
    ICUVersion,
}

#[derive(Clone, Copy)]
pub(crate) struct UnicodeFunction {
    pub operation: UnicodeOperation,
    pub entry: BuiltinRoutineCatalogEntry,
}

// PostgreSQL's text Const for the NFC default, including its varlena header.
const NFC_NODE: &str = "({CONST :consttype 25 :consttypmod -1 :constcollid 100 :constlen -1 :constbyval false :constisnull false :location -1 :constvalue 7 [ 28 0 0 0 78 70 67 ]})";

impl UnicodeFunction {
    const fn declaration(
        operation: UnicodeOperation,
        oid: i64,
        name: &'static str,
        source: &'static str,
        inputs: &'static [i64],
        result: Type,
    ) -> Self {
        let form = matches!(
            operation,
            UnicodeOperation::Normalize | UnicodeOperation::IsNormalized
        );
        Self {
            operation,
            entry: BuiltinRoutineCatalogEntry {
                source,
                default_arguments: form as usize,
                argument_defaults: if form { Some(NFC_NODE) } else { None },
                ..super::strict_scalar(oid, name, inputs, result as i64, "i", false)
            },
        }
    }

    pub(super) const fn entry(self) -> BuiltinRoutineCatalogEntry {
        self.entry
    }

    pub(crate) fn by_oid(oid: i64) -> Option<Self> {
        ROUTINES
            .iter()
            .find(|function| function.entry.oid == oid)
            .copied()
    }

    pub(crate) fn lookup(name: &str) -> Option<Self> {
        super::lookup_catalog_name(name, |local| {
            ROUTINES
                .iter()
                .find(|function| function.entry.name == local)
                .copied()
        })
    }

    pub(crate) fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        super::operation_for_call(name, binding, Self::by_oid, Self::lookup)
    }
}

const TEXT: &[i64] = &[Type::Text as i64];
const TEXT_WITH_FORM: &[i64] = &[Type::Text as i64, Type::Text as i64];
pub(super) const ROUTINES: &[UnicodeFunction] = &[
    UnicodeFunction::declaration(
        UnicodeOperation::Normalize,
        4350,
        "normalize",
        "unicode_normalize_func",
        TEXT_WITH_FORM,
        Type::Text,
    ),
    UnicodeFunction::declaration(
        UnicodeOperation::IsNormalized,
        4351,
        "is_normalized",
        "unicode_is_normalized",
        TEXT_WITH_FORM,
        Type::Bool,
    ),
    UnicodeFunction::declaration(
        UnicodeOperation::Assigned,
        6105,
        "unicode_assigned",
        "unicode_assigned",
        TEXT,
        Type::Bool,
    ),
    UnicodeFunction::declaration(
        UnicodeOperation::Version,
        4549,
        "unicode_version",
        "unicode_version",
        &[],
        Type::Text,
    ),
    UnicodeFunction::declaration(
        UnicodeOperation::ICUVersion,
        6099,
        "icu_unicode_version",
        "icu_unicode_version",
        &[],
        Type::Text,
    ),
];
