//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Row comparison strategies derived from the operator families and equality negators.

use std::sync::LazyLock;

use super::BinaryOperatorCatalogEntry;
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
                    strategy: 6,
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
