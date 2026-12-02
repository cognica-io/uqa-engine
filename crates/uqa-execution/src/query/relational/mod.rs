//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relational operator placement and execution boundaries.

pub mod context;
pub use context::{
    attach_lock_rows, build_set_projection, QueryExpressionFactory, RelationalContext,
    RowLockOperatorFactory,
};
pub mod aggregation;
pub mod filter;
pub mod limit;
pub mod operators;
pub mod ordering;
pub mod row_count;
mod window_output;
pub use operators::build_relational_operator;

#[derive(Default)]
pub struct RelationalResjunk {
    pub(super) constant_distinct_columns: Option<uqa_core::memory::Produced<Vec<usize>>>,
    pub distinct_on: Vec<(usize, uqa_sql::ast::InternalColumnRef)>,
    pub order_by: Vec<(usize, uqa_sql::ast::InternalColumnRef)>,
    key_memory: Option<uqa_core::memory::MemoryReservation>,
}

impl RelationalResjunk {
    fn install_keys(
        &mut self,
        distinct: uqa_core::memory::Produced<Vec<(usize, uqa_sql::ast::InternalColumnRef)>>,
        order: uqa_core::memory::Produced<Vec<(usize, uqa_sql::ast::InternalColumnRef)>>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) {
        let (distinct, distinct_memory) = distinct.into_parts();
        let (order, order_memory) = order.into_parts();
        self.distinct_on = distinct;
        self.order_by = order;
        self.key_memory = control.combine(distinct_memory, order_memory);
    }

    fn internal_columns(&self) -> impl Iterator<Item = uqa_sql::ast::InternalColumnRef> + '_ {
        self.distinct_on
            .iter()
            .chain(&self.order_by)
            .map(|(_, column)| *column)
    }

    pub fn columns(&self) -> Vec<uqa_sql::ast::InternalColumnRef> {
        self.internal_columns().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.distinct_on.is_empty() && self.order_by.is_empty()
    }
}

pub mod output;
pub mod project_row;
pub mod values;

pub mod sets;
