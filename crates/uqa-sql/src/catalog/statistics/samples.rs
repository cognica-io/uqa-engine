//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Local and inherited samples belong to one statistics object. Replacing the definition retires both samples, including those in a temporary schema over a permanent table.

use super::{data, StatisticsKeys};
use crate::{ast::StatisticsKind, catalog::VirtualRelation};
use serde::{Deserialize, Serialize};
use uqa_core::Value;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatisticsSamples {
    pub local: Option<StatisticsSample>,
    pub inherited: Option<StatisticsSample>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatisticsSample {
    pub ndistinct: Value,
    pub dependencies: Value,
    pub mcv: Value,
    pub expressions: Value,
}

impl StatisticsSamples {
    pub fn get(&self, inherited: bool) -> Option<&StatisticsSample> {
        if inherited {
            self.inherited.as_ref()
        } else {
            self.local.as_ref()
        }
    }

    pub fn replace(&mut self, inherited: bool, sample: StatisticsSample) {
        if inherited {
            self.inherited = Some(sample);
        } else {
            self.local = Some(sample);
        }
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (bool, &StatisticsSample)> {
        [false, true]
            .into_iter()
            .filter_map(|inherited| Some((inherited, self.get(inherited)?)))
    }
}

impl StatisticsSample {
    pub(crate) fn fields(&self) -> [&Value; 4] {
        [
            &self.ndistinct,
            &self.dependencies,
            &self.mcv,
            &self.expressions,
        ]
    }

    pub fn expression_type_oid() -> u32 {
        VirtualRelation::PgStatistic
            .row_descriptor()
            .expect("pg_statistic row type")
            .row_type
    }

    pub fn valid_for(&self, keys: &StatisticsKeys) -> bool {
        let width = keys.columns.len() + keys.expressions.len();
        for kind in StatisticsKind::ALL {
            let value = match kind {
                StatisticsKind::NDistinct => &self.ndistinct,
                StatisticsKind::Dependencies => &self.dependencies,
                StatisticsKind::MCV => &self.mcv,
            };
            match value {
                Value::Null => (),
                Value::Bytes(bytes)
                    if keys.kinds.contains(&kind) && data::valid_header(kind, bytes, width) =>
                {
                    ()
                }
                _ => return false,
            }
        }
        match &self.expressions{
            Value::Null=>keys.expressions.is_empty(),
            Value::Array(array)=>!keys.expressions.is_empty() && array.element_type_oid()==Some(Self::expression_type_oid())&&array.elements().len()==keys.expressions.len()&&array.elements().iter().all(|item|matches!(item, Value::Record(record) if record.type_oid()==Some(Self::expression_type_oid()))),
            _=>false,
        }
    }
}
