//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A statistics object goes with its plain columns (or its table if there are
//! none). Expressions also depend on everything they reference.

use super::{ColumnScope, DependencyBuilder, References};
use uqa_sql::{
    catalog::dependencies::{DependencyKind, ObjectAddress, STATISTIC_EXT_CLASS},
    SQLError,
};

impl DependencyBuilder<'_> {
    pub(super) fn record_statistics(&mut self) -> Result<(), SQLError> {
        for row in self
            .catalog
            .snapshot()
            .definitions
            .statistics_objects
            .values()
        {
            let address = ObjectAddress::whole(STATISTIC_EXT_CLASS, row.oid.get());
            let table = self.relation_object(row.table_oid)?.clone();
            let mut columns = References::default();
            for &number in &row.keys.columns {
                columns.add_column(row.table_oid, i32::from(number));
            }
            if columns.is_empty() {
                columns.add_relation(row.table_oid);
            }
            self.recorder
                .record_references(address, columns, DependencyKind::Auto);
            let scope = ColumnScope::Relation(row.table_oid, &table);
            let mut expressions = References::default();
            for expression in &row.keys.expressions {
                self.expressions()
                    .collect(expression, scope, &mut expressions)?;
            }
            self.recorder.record_single_relation(
                address,
                expressions,
                row.table_oid,
                (DependencyKind::Normal, DependencyKind::Auto),
                false,
            );
        }
        Ok(())
    }
}
