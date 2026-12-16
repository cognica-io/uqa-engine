//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Row comparison strategies derived from the operator families and equality negators.

use std::sync::LazyLock;

use super::BinaryOperatorCatalogEntry;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

const NOT_EQUAL: i16 = (pg_query::protobuf::CompareType::CompareNe as i16)
    - (pg_query::protobuf::CompareType::CompareInvalid as i16);
use crate::catalog::{
    access_methods::BTREE,
    index::operator_families::{FamilyOperator, BTREE_EQUAL_STRATEGY, FAMILY_OPERATORS},
    operators::builtin_operator,
};

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Interpretation {
    operator: u32,
    family: u32,
    strategy: i16,
}

const fn equality_negator(member: FamilyOperator) -> u32 {
    if member.strategy == BTREE_EQUAL_STRATEGY {
        if let Some(operator) = builtin_operator(member.operator) {
            return operator.negator;
        }
    }
    0
}

const MEMBER_COUNT: usize = {
    let mut count = 0;
    let mut i = 0;
    while i < FAMILY_OPERATORS.len() {
        let member = FAMILY_OPERATORS[i];
        if member.method == BTREE.oid.0 && member.sort_family == 0 {
            count += 1 + (equality_negator(member) != 0) as usize;
        }
        i += 1;
    }
    count
};

static MEMBERS: LazyLock<[Interpretation; MEMBER_COUNT]> = LazyLock::new(|| {
    let mut entries = [Interpretation {
        operator: 0,
        family: 0,
        strategy: 0,
    }; MEMBER_COUNT];
    let mut next = entries.iter_mut();
    for &member in FAMILY_OPERATORS {
        if member.method == BTREE.oid.0 && member.sort_family == 0 {
            *next.next().expect("B-tree search strategy") = Interpretation {
                operator: member.operator,
                family: member.family,
                strategy: member.strategy,
            };
            let negator = equality_negator(member);
            if negator != 0 {
                *next.next().expect("B-tree equality negator") = Interpretation {
                    operator: negator,
                    family: member.family,
                    strategy: NOT_EQUAL,
                };
            }
        }
    }
    debug_assert!(next.next().is_none());
    entries.sort_unstable();
    entries
});

impl BinaryOperatorCatalogEntry {
    /// Return comparison strategies in family OID order for this exact overload.
    pub(crate) fn row_comparison_interpretations(self) -> impl Iterator<Item = (i64, i64)> {
        let start = MEMBERS.partition_point(|entry| i64::from(entry.operator) < self.oid);
        MEMBERS[start..]
            .iter()
            .take_while(move |entry| i64::from(entry.operator) == self.oid)
            .map(|entry| (i64::from(entry.strategy), i64::from(entry.family)))
    }
}

impl crate::catalog::index::operator_families::declared::IndexSupport {
    /// Search strategies for a resolved operator, including an equality
    /// member's negator, in family OID order.
    pub fn row_comparison_strategies(
        &self,
        oid: u32,
        operators: &crate::catalog::operators::declared::Operators,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<(i64, i64)>>, crate::SQLError> {
        let negator = operators
            .get(&oid)
            .and_then(|op| op.links.negator)
            .map(std::num::NonZeroU32::get);
        let mut options = ProductionVec::new(*control);
        for member in self.family_operators() {
            control.check()?;
            if member.method != BTREE.oid.0 || member.sort_family != 0 {
                continue;
            }
            let strategy = if member.operator == oid {
                member.strategy
            } else if member.strategy == BTREE_EQUAL_STRATEGY && Some(member.operator) == negator {
                NOT_EQUAL
            } else {
                continue;
            };
            options.push_produced(control.finish(
                (i64::from(strategy), i64::from(member.family)),
                control.empty_reservation(),
            )?)?;
        }
        let (mut options, memory) = options.finish()?.into_parts();
        options.sort_unstable_by_key(|(_, family)| *family);
        Ok(control.finish(options, memory)?)
    }
}
