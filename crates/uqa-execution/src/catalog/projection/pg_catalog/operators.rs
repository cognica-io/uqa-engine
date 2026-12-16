//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Operators and the strategy and support members of their index families.

use super::super::{
    helpers::rows::{bool_value, int_value, row, str_value},
    CatalogRequest,
};
use uqa_sql::ResultRow;

pub(in crate::catalog::projection) fn operators(
    catalog: &crate::catalog::CatalogReadView,
    request: &CatalogRequest,
) -> Vec<ResultRow> {
    catalog
        .operator_rows()
        .filter(|op| request.matches_name("oprname", op.name))
        .map(|op| {
            row([
                ("oid", int_value(i64::from(op.oid))),
                ("oprname", str_value(op.name)),
                ("oprnamespace", int_value(op.namespace)),
                ("oprowner", int_value(op.owner.oid)),
                ("oprkind", str_value(op.kind())),
                ("oprcanmerge", bool_value(op.can_merge)),
                ("oprcanhash", bool_value(op.can_hash)),
                ("oprleft", int_value(i64::from(op.left))),
                ("oprright", int_value(i64::from(op.right))),
                ("oprresult", int_value(i64::from(op.result))),
                ("oprcom", int_value(i64::from(op.commutator))),
                ("oprnegate", int_value(i64::from(op.negator))),
                ("oprcode", int_value(i64::from(op.function))),
                ("oprrest", int_value(i64::from(op.restrict))),
                ("oprjoin", int_value(i64::from(op.join))),
            ])
        })
        .collect()
}

pub(in crate::catalog::projection) fn family_operators(
    catalog: &crate::catalog::CatalogReadView,
) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .index_support
        .family_operators()
        .map(|m| {
            row([
                ("oid", int_value(i64::from(m.oid))),
                ("amopfamily", int_value(i64::from(m.family))),
                ("amoplefttype", int_value(i64::from(m.left_type))),
                ("amoprighttype", int_value(i64::from(m.right_type))),
                ("amopstrategy", int_value(i64::from(m.strategy))),
                ("amoppurpose", str_value(m.purpose())),
                ("amopopr", int_value(i64::from(m.operator))),
                ("amopmethod", int_value(i64::from(m.method))),
                ("amopsortfamily", int_value(i64::from(m.sort_family))),
            ])
        })
        .collect()
}

pub(in crate::catalog::projection) fn support_procedures(
    catalog: &crate::catalog::CatalogReadView,
) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .index_support
        .support_procedures()
        .map(|p| {
            row([
                ("oid", int_value(i64::from(p.oid))),
                ("amprocfamily", int_value(i64::from(p.family))),
                ("amproclefttype", int_value(i64::from(p.left_type))),
                ("amprocrighttype", int_value(i64::from(p.right_type))),
                ("amprocnum", int_value(i64::from(p.number))),
                ("amproc", int_value(i64::from(p.function))),
            ])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use uqa_sql::catalog::index::operator_families::SUPPORT_PROCEDURES;

    #[test]
    fn operator_catalog_routines_resolve_to_pg_proc() {
        let known = crate::catalog::projection::builtin_routines::builtin_routine_identities()
            .map(|routine| routine.oid)
            .collect::<BTreeSet<_>>();
        for operator in uqa_sql::catalog::operators::OPERATORS {
            assert!(known.contains(&operator.function));
            for oid in [operator.restrict, operator.join] {
                assert!(oid == 0 || known.contains(&oid));
            }
        }
        assert!(SUPPORT_PROCEDURES
            .iter()
            .all(|proc| known.contains(&proc.function)));
    }
}
