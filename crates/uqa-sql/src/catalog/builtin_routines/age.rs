//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apache AGE functions used by label relation defaults. The catalog
//! identity belongs to the extension's declared entry point.

use super::BuiltinRoutineCatalogEntry;
use crate::catalog::{
    ag_label_id, oids::relation_oid, type_metadata::pg_type_oid, AGEBaseType, AG_CATALOG_SCHEMA,
};
use crate::ColumnType;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AGEFunction {
    LabelID,
    GraphID,
    Map,
    EmptyMap,
}

impl AGEFunction {
    pub const ALL: [Self; 4] = [Self::LabelID, Self::GraphID, Self::Map, Self::EmptyMap];

    pub const fn name(self) -> &'static str {
        match self {
            Self::LabelID => "_label_id",
            Self::GraphID => "_graphid",
            Self::Map | Self::EmptyMap => "agtype_build_map",
        }
    }

    const fn source(self) -> &'static str {
        match self {
            Self::EmptyMap => "agtype_build_map_noargs",
            _ => self.name(),
        }
    }

    pub const fn oid(self) -> i64 {
        relation_oid("proc", AG_CATALOG_SCHEMA, self.source())
    }

    pub fn result_type(self) -> ColumnType {
        match self {
            Self::LabelID => ag_label_id(),
            Self::GraphID => AGEBaseType::GraphID.column_type(),
            Self::Map | Self::EmptyMap => AGEBaseType::Value.column_type(),
        }
    }

    fn index(oid: i64) -> Option<usize> {
        const OIDS: [i64; AGEFunction::ALL.len()] = {
            let mut ids = [0; AGEFunction::ALL.len()];
            let mut index = 0;
            while index < ids.len() {
                ids[index] = AGEFunction::ALL[index].oid();
                index += 1;
            }
            ids
        };
        OIDS.iter().position(|&id| id == oid)
    }

    pub fn by_oid(oid: i64) -> Option<Self> {
        Self::index(oid).map(|i| Self::ALL[i])
    }

    pub(super) fn entry_by_oid(oid: i64) -> Option<&'static BuiltinRoutineCatalogEntry> {
        static ENTRIES: LazyLock<[BuiltinRoutineCatalogEntry; AGEFunction::ALL.len()]> =
            LazyLock::new(|| AGEFunction::ALL.map(AGEFunction::entry));
        Self::index(oid).map(|i| &ENTRIES[i])
    }

    pub fn bound(oid: Option<std::num::NonZeroU32>) -> Option<Self> {
        Self::by_oid(i64::from(oid?.get()))
    }

    pub(crate) fn resolve(
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
        arity: usize,
    ) -> Option<Self> {
        if let Some(selected) = binding {
            return if selected.builtin {
                Self::bound(selected.builtin_oid)
            } else {
                None
            };
        }
        let identity = uqa_core::RelationIdentity::borrowed_reference(name)?;
        if identity
            .schema
            .is_some_and(|schema| schema != uqa_core::RelationName::decoded(AG_CATALOG_SCHEMA))
        {
            return None;
        }
        Self::ALL.into_iter().find(|op| {
            identity.name == uqa_core::RelationName::decoded(op.name())
                && (*op != Self::Map || arity > 0)
        })
    }

    pub fn entry(self) -> BuiltinRoutineCatalogEntry {
        static NAMES: LazyLock<[i64; 2]> = LazyLock::new(|| [pg_type_oid(&ColumnType::Name); 2]);
        static PARTS: LazyLock<[i64; 2]> = LazyLock::new(|| {
            [
                pg_type_oid(&ColumnType::Integer),
                pg_type_oid(&ColumnType::BigInteger),
            ]
        });
        let arguments: &'static [i64] = match self {
            Self::LabelID => &*NAMES,
            Self::GraphID => &*PARTS,
            Self::Map => &[crate::ast::ExpressionPseudoType::Any as i64],
            Self::EmptyMap => &[],
        };
        BuiltinRoutineCatalogEntry {
            oid: self.oid(),
            name: self.name(),
            kind: "f",
            strict: false,
            volatility: if self == Self::LabelID { "s" } else { "i" },
            parallel: "s",
            leakproof: false,
            return_type: pg_type_oid(&self.result_type()),
            argument_types: arguments,
            argument_names: &[],
            default_arguments: 0,
            argument_defaults: None,
            source: self.source(),
        }
    }
}
