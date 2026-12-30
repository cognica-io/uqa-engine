//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apache AGE functions for graph management, label defaults and field conversions. The catalog
//! identity belongs to the extension's declared entry point.

use super::BuiltinRoutineCatalogEntry;
use crate::catalog::{
    ag_label_id, oids::relation_oid, type_metadata::pg_type_oid, AGEBaseType, AG_CATALOG_SCHEMA,
};
use crate::ColumnType;
use std::sync::LazyLock;
mod casts;
mod lifecycle;
mod operators;
mod support;
pub use casts::AGECast;
pub use lifecycle::AGELifecycleCommand;
pub(crate) use operators::AGEIndexFamily;
pub use operators::AGEOperator;
pub(crate) use support::AGECallback;
pub use support::AGEIndexFunction;

/// AGE's SQL wrappers use a string body in `prosrc`. Only C symbols load the library.
pub(super) enum Implementation {
    C(&'static str),
    SQL(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AGEFunction {
    Lifecycle(AGELifecycleCommand),
    LabelID,
    GraphID,
    Map,
    EmptyMap,
    Cast(AGECast),
    Operator(AGEOperator),
    Index(AGEIndexFunction),
}

impl AGEFunction {
    const NAMED: &[Self] = &[
        Self::LabelID,
        Self::GraphID,
        Self::Map,
        Self::EmptyMap,
        Self::Index(AGEIndexFunction::CompareGraphIDs),
        Self::Index(AGEIndexFunction::HashGraphID),
        Self::Index(AGEIndexFunction::CompareValues),
        Self::Index(AGEIndexFunction::HashValue),
        Self::Index(AGEIndexFunction::CompareGINKeys),
        Self::Lifecycle(AGELifecycleCommand::CreateGraph),
        Self::Lifecycle(AGELifecycleCommand::DropGraph),
        Self::Lifecycle(AGELifecycleCommand::GraphExists),
        Self::Lifecycle(AGELifecycleCommand::CreateVertexLabel),
        Self::Lifecycle(AGELifecycleCommand::CreateEdgeLabel),
        Self::Lifecycle(AGELifecycleCommand::DropLabel),
        Self::Lifecycle(AGELifecycleCommand::AlterGraph),
    ];
    pub const ALL: [Self; Self::NAMED.len() + AGECast::ALL.len() + AGEOperator::ALL.len()] = {
        let mut operations =
            [Self::LabelID; Self::NAMED.len() + AGECast::ALL.len() + AGEOperator::ALL.len()];
        let mut i = 0;
        while i < operations.len() {
            operations[i] = if i < Self::NAMED.len() {
                Self::NAMED[i]
            } else if i < Self::NAMED.len() + AGECast::ALL.len() {
                Self::Cast(AGECast::ALL[i - Self::NAMED.len()])
            } else {
                Self::Operator(AGEOperator::ALL[i - Self::NAMED.len() - AGECast::ALL.len()])
            };
            i += 1;
        }
        operations
    };

    pub const fn name(self) -> &'static str {
        match self {
            Self::Lifecycle(command) => command.name(),
            Self::Cast(cast) => cast.name,
            Self::Operator(row) => row.name(),
            Self::Index(proc) => proc.name(),
            Self::LabelID => "_label_id",
            Self::GraphID => "_graphid",
            Self::Map | Self::EmptyMap => "agtype_build_map",
        }
    }

    pub(super) const fn implementation(self) -> Implementation {
        match self {
            Self::Lifecycle(AGELifecycleCommand::GraphExists) => {
                Implementation::C("age_graph_exists")
            }
            Self::EmptyMap => Implementation::C("agtype_build_map_noargs"),
            Self::Operator(row) => row.implementation(),
            _ => Implementation::C(self.name()),
        }
    }

    const fn source(self) -> &'static str {
        match self.implementation() {
            Implementation::C(symbol) => symbol,
            Implementation::SQL(body) => body,
        }
    }

    pub const fn oid(self) -> i64 {
        match self {
            Self::Operator(row) => row.oid("proc", row.name()),
            _ => relation_oid("proc", AG_CATALOG_SCHEMA, self.source()),
        }
    }

    pub fn result_type(self) -> ColumnType {
        match self {
            Self::Lifecycle(command) => command.result_type(),
            Self::Cast(cast) => cast.target_type(),
            Self::Operator(row) => row.result_type(),
            Self::Index(_) => ColumnType::Integer,
            Self::LabelID => ag_label_id(),
            Self::GraphID => AGEBaseType::GraphID.column_type(),
            Self::Map | Self::EmptyMap => AGEBaseType::Value.column_type(),
        }
    }

    const fn index(oid: i64) -> Option<usize> {
        const OIDS: [i64; AGEFunction::ALL.len()] = {
            let mut ids = [0; AGEFunction::ALL.len()];
            let mut index = 0;
            while index < ids.len() {
                ids[index] = AGEFunction::ALL[index].oid();
                index += 1;
            }
            ids
        };
        if oid < crate::catalog::oids::FIRST_GENBKI_OBJECT_ID as i64 {
            return None;
        }
        let mut i = 0;
        while i < OIDS.len() {
            if OIDS[i] == oid {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    pub const fn by_oid(oid: i64) -> Option<Self> {
        match Self::index(oid) {
            Some(i) => Some(Self::ALL[i]),
            None => None,
        }
    }

    fn callables() -> &'static [BuiltinRoutineCatalogEntry] {
        static ENTRIES: LazyLock<[BuiltinRoutineCatalogEntry; AGEFunction::ALL.len()]> =
            LazyLock::new(|| AGEFunction::ALL.map(AGEFunction::entry));
        &*ENTRIES
    }

    /// Include access method callbacks in the catalog without admitting
    /// their internal arguments through ordinary SQL expression binding.
    pub fn entries() -> impl Iterator<Item = BuiltinRoutineCatalogEntry> {
        Self::callables()
            .iter()
            .chain(AGECallback::entries())
            .copied()
    }

    pub fn entry_by_oid(oid: i64) -> Option<&'static BuiltinRoutineCatalogEntry> {
        Self::index(oid)
            .map(|i| &Self::callables()[i])
            .or_else(|| AGECallback::entry_by_oid(oid))
    }

    pub fn bound(oid: Option<std::num::NonZeroU32>) -> Option<Self> {
        Self::by_oid(i64::from(oid?.get()))
    }

    pub(crate) fn lifecycle(
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
    ) -> Option<AGELifecycleCommand> {
        Self::matching(Self::NAMED, name, binding).find_map(|function| match function {
            Self::Lifecycle(command) => Some(command),
            _ => None,
        })
    }

    pub(crate) fn resolve(
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
        arity: usize,
    ) -> Option<Self> {
        Self::overloads(name, binding, arity).next()
    }

    pub(crate) fn overloads<'a>(
        name: &'a str,
        binding: Option<&crate::ast::FunctionBinding>,
        arity: usize,
    ) -> impl Iterator<Item = Self> + 'a {
        let bound = binding.is_some();
        Self::matching(&Self::ALL, name, binding).filter(move |operation| {
            bound
                || match operation {
                    Self::Map => arity > 0,
                    Self::EmptyMap => arity == 0,
                    _ => true,
                }
        })
    }

    fn matching<'a>(
        entries: &'static [Self],
        name: &'a str,
        binding: Option<&crate::ast::FunctionBinding>,
    ) -> impl Iterator<Item = Self> + 'a {
        let selected = binding
            .filter(|b| b.builtin)
            .and_then(|b| Self::bound(b.builtin_oid));
        let local = if binding.is_none() {
            uqa_core::RelationIdentity::borrowed_reference(name)
                .filter(|id| {
                    id.schema.is_none_or(|schema| {
                        schema == uqa_core::RelationName::decoded(AG_CATALOG_SCHEMA)
                    })
                })
                .map(|id| id.name)
        } else {
            None
        };
        entries.iter().copied().filter(move |op| {
            Some(*op) == selected
                || local.is_some_and(|name| name == uqa_core::RelationName::decoded(op.name()))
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
            Self::Lifecycle(command) => return command.entry(),
            Self::Cast(cast) => cast.arguments(),
            Self::Operator(row) => row.arguments(),
            Self::Index(proc) => proc.arguments(),
            Self::LabelID => &*NAMES,
            Self::GraphID => &*PARTS,
            Self::Map => &[crate::ast::ExpressionPseudoType::Any as i64],
            Self::EmptyMap => &[],
        };
        BuiltinRoutineCatalogEntry {
            oid: self.oid(),
            name: self.name(),
            kind: "f",
            strict: match self {
                Self::Operator(row) => row.strict(),
                Self::Index(proc) => proc.strict(),
                _ => matches!(self, Self::Cast(_)),
            },
            volatility: match self {
                Self::LabelID => "s",
                Self::Operator(row) => row.volatility(),
                Self::Index(proc) => proc.volatility(),
                _ => "i",
            },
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
