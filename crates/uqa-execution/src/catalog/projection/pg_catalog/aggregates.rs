//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `pg_aggregate` rows from the SQL built-in aggregate catalog.

use super::super::helpers::rows::{bool_value, int_value, row, str_value};
use uqa_core::Value;
use uqa_sql::{catalog::aggregates::builtin_aggregates, ResultRow};

pub(in crate::catalog::projection) fn rows() -> Vec<ResultRow> {
    builtin_aggregates()
        .map(|entry| {
            row([
                ("aggfnoid", int_value(i64::from(entry.fn_oid))),
                ("aggkind", str_value(char::from(entry.kind))),
                (
                    "aggnumdirectargs",
                    int_value(i64::from(entry.num_direct_args)),
                ),
                ("aggtransfn", int_value(i64::from(entry.trans_fn))),
                ("aggfinalfn", int_value(i64::from(entry.final_fn))),
                ("aggcombinefn", int_value(i64::from(entry.combine_fn))),
                ("aggserialfn", int_value(i64::from(entry.serial_fn))),
                ("aggdeserialfn", int_value(i64::from(entry.deserial_fn))),
                ("aggmtransfn", int_value(i64::from(entry.mtrans_fn))),
                ("aggminvtransfn", int_value(i64::from(entry.minvtrans_fn))),
                ("aggmfinalfn", int_value(i64::from(entry.mfinal_fn))),
                ("aggfinalextra", bool_value(entry.final_extra)),
                ("aggmfinalextra", bool_value(entry.mfinal_extra)),
                ("aggfinalmodify", str_value(char::from(entry.final_modify))),
                (
                    "aggmfinalmodify",
                    str_value(char::from(entry.mfinal_modify)),
                ),
                ("aggsortop", int_value(i64::from(entry.sort_op))),
                ("aggtranstype", int_value(i64::from(entry.trans_type))),
                ("aggtransspace", int_value(i64::from(entry.trans_space))),
                ("aggmtranstype", int_value(i64::from(entry.mtrans_type))),
                ("aggmtransspace", int_value(i64::from(entry.mtrans_space))),
                ("agginitval", entry.init_val.map_or(Value::Null, str_value)),
                (
                    "aggminitval",
                    entry.minit_val.map_or(Value::Null, str_value),
                ),
            ])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pg_aggregate_projects_all_postgresql_18_entries_with_declared_width() {
        let projected = rows();
        assert_eq!(projected.len(), 161);
        assert!(projected.iter().all(|row| row.len() == 22));
        let sum_int4 = projected
            .iter()
            .find(|row| row["aggfnoid"] == Value::Int(2108))
            .expect("sum(int4)");
        assert_eq!(sum_int4["aggkind"], Value::Str("n".into()));
        assert_eq!(sum_int4["aggtransfn"], Value::Int(1841));
        assert_eq!(sum_int4["aggfinalfn"], Value::Int(0));
        assert_eq!(sum_int4["agginitval"], Value::Null);
        assert_eq!(sum_int4["aggminitval"], Value::Str("{0,0}".into()));
    }
}
