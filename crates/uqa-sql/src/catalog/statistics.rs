//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Extended statistics are named schema objects with durable relation and attribute identities.

pub mod data;
mod samples;
mod stored;
pub use samples::{StatisticsSample, StatisticsSamples};

use super::{
    named_definitions::{sealed, CapturedDefinitions, DefinitionRegistry, StoredDefinition},
    roles::RoleIdentity,
};
use crate::{
    ast::{Expr, StatisticsKind},
    plan::copy::capture_stored_with_control,
    SQLError,
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uqa_core::{
    memory::{Produced, ProductionControl},
    RelationIdentity,
};

pub type StatisticsObjects = DefinitionRegistry<RelationIdentity, StatisticsObject>;
pub type CapturedStatisticsObjects = CapturedDefinitions<RelationIdentity, StatisticsObject>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatisticsObject {
    pub oid: NonZeroU32,
    pub owner: RoleIdentity,
    pub table_oid: u32,
    pub temporary: bool,
    pub target: Option<i16>,
    pub keys: StatisticsKeys,
    pub samples: StatisticsSamples,
}

/// Columns use attribute order. Expressions follow them in input order and use bound routine identities.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatisticsKeys {
    pub columns: Vec<i16>,
    pub expressions: Vec<Expr>,
    pub kinds: Vec<StatisticsKind>,
}

impl StatisticsKeys {
    /// The expression code is implicit whenever at least one expression is present.
    pub fn codes(&self) -> impl Iterator<Item = char> + '_ {
        self.kinds
            .iter()
            .map(|kind| kind.code())
            .chain((!self.expressions.is_empty()).then_some('e'))
    }

    pub fn depends_on_column(&self, number: i16, name: &str) -> bool {
        self.columns.contains(&number)
            || self
                .expressions
                .iter()
                .any(|expr| crate::schema::dependencies::schema_expr_depends_on_column(expr, name))
    }
}

impl StatisticsObjects {
    pub fn by_oid(&self, oid: u32) -> Option<(&RelationIdentity, &StatisticsObject)> {
        self.iter().find(|(_, row)| row.oid.get() == oid)
    }
}

impl StatisticsObject {
    pub fn valid_definition(&self) -> bool {
        use crate::schema::statistics::{MAX_DIMENSIONS, MAX_TARGET};
        let keys = &self.keys;
        let dimensions = keys.columns.len().saturating_add(keys.expressions.len());
        self.table_oid != 0
            && self.owner.is_valid()
            && self.target.is_none_or(|v| (0..=MAX_TARGET).contains(&v))
            && (1..=MAX_DIMENSIONS).contains(&dimensions)
            && self
                .samples
                .iter()
                .all(|(_, sample)| sample.valid_for(keys))
            && keys.columns.iter().all(|&n| n > 0)
            && keys.columns.windows(2).all(|pair| pair[0] < pair[1])
            && keys
                .expressions
                .iter()
                .enumerate()
                .all(|(i, expr)| !keys.expressions[..i].contains(expr))
            && StatisticsKind::ALL
                .into_iter()
                .filter(|kind| keys.kinds.contains(kind))
                .eq(keys.kinds.iter().copied())
            && if dimensions == 1 {
                keys.columns.is_empty() && keys.kinds.is_empty()
            } else {
                !keys.kinds.is_empty()
            }
    }
}

impl sealed::Definition for StatisticsObject {}
impl StoredDefinition<RelationIdentity> for StatisticsObject {
    fn is_temporary(&self, name: &RelationIdentity) -> bool {
        self.temporary || super::temporary_namespace::is_temporary_schema_name(&name.schema)
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        capture_stored_with_control(self, control)
    }
}
