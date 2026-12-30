//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The AGE installation defines one default operator class per family.
//! Strategy slots follow the declaration, including the distinct upper
//! bounds for agtype and graphid.

use super::{
    AGEBaseType, AGEFunction, AGEOperator, Access, Graph, Op, Operation, AG_CATALOG_SCHEMA, T,
};
use crate::catalog::{
    access_methods::{AccessMethod, BTREE, GIN, HASH},
    builtin_routines::{AGECallback, AGEIndexFunction},
    index::operator_families::{slots, FamilyOperator, SupportProcedure, BTREE_EQUAL_STRATEGY},
    oids::{binary_signature_oid, relation_oid},
    operators::OperandType,
};
use Operation::{Access as Inspect, Compare};

#[derive(Clone, Copy)]
pub(crate) struct AGEIndexFamily {
    pub(crate) name: &'static str,
    pub(crate) input: AGEBaseType,
    pub(crate) method: AccessMethod,
    pub(crate) key: u32,
    primary: AGEIndexFunction,
    strategies: &'static [(i16, Operation)],
    callbacks: &'static [(i16, AGECallback)],
}

impl AGEIndexFamily {
    pub(crate) const GRAPH_ID: Self = Self {
        name: "graphid_ops",
        input: AGEBaseType::GraphID,
        method: BTREE,
        key: 0,
        primary: AGEIndexFunction::CompareGraphIDs,
        strategies: &[
            (1, Compare(Op::Less)),
            (2, Compare(Op::LessEqual)),
            (BTREE_EQUAL_STRATEGY, Compare(Op::Equal)),
            (4, Compare(Op::GreaterEqual)),
            (5, Compare(Op::Greater)),
        ],
        callbacks: &[(slots::SORT_SUPPORT, AGECallback::SortGraphIDs)],
    };
    pub(crate) const VALUE: Self = Self {
        name: "agtype_ops_btree",
        input: AGEBaseType::Value,
        method: BTREE,
        key: 0,
        primary: AGEIndexFunction::CompareValues,
        strategies: &[
            (1, Compare(Op::Less)),
            (2, Compare(Op::LessEqual)),
            (BTREE_EQUAL_STRATEGY, Compare(Op::Equal)),
            (4, Compare(Op::Greater)),
            (5, Compare(Op::GreaterEqual)),
        ],
        callbacks: &[],
    };
    pub(crate) const OTHER: [Self; 3] = [
        Self::hash(
            "graphid_ops_hash",
            AGEBaseType::GraphID,
            AGEIndexFunction::HashGraphID,
        ),
        Self::hash(
            "agtype_ops_hash",
            AGEBaseType::Value,
            AGEIndexFunction::HashValue,
        ),
        Self {
            name: "gin_agtype_ops",
            input: AGEBaseType::Value,
            method: GIN,
            key: OperandType::Text as u32,
            primary: AGEIndexFunction::CompareGINKeys,
            strategies: &[
                (7, Inspect(Access::Contains)),
                (8, Inspect(Access::ContainedBy)),
                (9, Inspect(Access::Exists)),
                (10, Inspect(Access::Any)),
                (11, Inspect(Access::All)),
                (12, Inspect(Access::ContainsTop)),
                (13, Inspect(Access::ContainedByTop)),
            ],
            callbacks: &[
                (2, AGECallback::Extract),
                (3, AGECallback::Query),
                (4, AGECallback::Consistent),
                (6, AGECallback::TriConsistent),
            ],
        },
    ];

    const fn hash(name: &'static str, input: AGEBaseType, primary: AGEIndexFunction) -> Self {
        Self {
            name,
            input,
            method: HASH,
            key: 0,
            primary,
            strategies: &[(
                crate::catalog::index::operator_families::HASH_EQUAL_STRATEGY,
                Compare(Op::Equal),
            )],
            callbacks: &[],
        }
    }

    pub(crate) fn all() -> impl Iterator<Item = Self> {
        [Self::GRAPH_ID, Self::VALUE].into_iter().chain(Self::OTHER)
    }

    pub(crate) const fn family_oid(self) -> u32 {
        relation_oid("opfamily", AG_CATALOG_SCHEMA, self.name) as u32
    }

    pub(crate) const fn class_oid(self) -> u32 {
        relation_oid("opclass", AG_CATALOG_SCHEMA, self.name) as u32
    }

    pub(crate) const fn primary_oid(self) -> u32 {
        AGEFunction::Index(self.primary).oid() as u32
    }

    pub(crate) fn operators(self) -> impl Iterator<Item = FamilyOperator> {
        let input = self.input.oid();
        let operand = Graph(match self.input {
            AGEBaseType::GraphID => T::GraphID,
            AGEBaseType::Value => T::AGType,
        });
        self.strategies.iter().map(move |&(strategy, operation)| {
            let selected = AGEOperator {
                inputs: [operand; 2],
                operation,
            };
            let symbol = selected.symbol();
            FamilyOperator {
                oid: binary_signature_oid(
                    "amop",
                    AG_CATALOG_SCHEMA,
                    self.name,
                    [symbol, self.input.name()],
                ) as u32,
                family: self.family_oid(),
                left_type: input,
                right_type: input,
                strategy,
                operator: selected.oid("operator", symbol) as u32,
                method: self.method.oid.0,
                sort_family: 0,
            }
        })
    }

    pub(crate) fn procedures(self) -> impl Iterator<Item = SupportProcedure> {
        let slot = if self.method == HASH {
            slots::HASH_STANDARD
        } else {
            slots::COMPARISON
        };
        let input = self.input.oid();
        let procedure = move |number, name, function| SupportProcedure {
            oid: binary_signature_oid(
                "amproc",
                AG_CATALOG_SCHEMA,
                self.name,
                [name, self.input.name()],
            ) as u32,
            family: self.family_oid(),
            left_type: input,
            right_type: input,
            number,
            function,
        };
        std::iter::once(procedure(slot, self.primary.name(), self.primary_oid())).chain(
            self.callbacks
                .iter()
                .map(move |&(number, entry)| procedure(number, entry.name(), entry.oid() as u32)),
        )
    }
}
