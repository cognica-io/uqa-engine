//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL semantics shared by static analysis and runtime adapters.

pub mod age_cypher;
pub mod aggregates;
mod cte_order;
pub(crate) use cte_order::analysis::CTEAnalysis;
pub mod cte_strategy;
mod ctes;
pub(crate) use cte_order::cte_positions_with_work;
pub use cte_order::{
    order_cte_plans_with_control, planned_cte_declarations_with_control,
    reachable_command_cte_order_with_control, reachable_cte_declarations_with_control,
    reachable_query_cte_order_with_control,
};
mod expression_shape;
mod functions;
pub use functions::FunctionName;
mod input_values;
mod membership;
pub mod names;
pub use input_values::{
    try_visit_input_values, try_visit_input_values_with_control, visit_input_values,
};
mod projection;
mod source_shape;
pub use ctes::*;
pub use expression_shape::*;
pub use functions::*;
pub use membership::*;
pub use projection::*;
pub use source_shape::*;

pub const DOC_ID_COLUMN: &str = "_doc_id";
pub const SCORE_COLUMN: &str = "_score";
pub const TABLE_OID_COLUMN: &str = crate::schema::columns::SystemAttribute::TableOID.name();
pub const XMIN_COLUMN: &str = crate::schema::columns::SystemAttribute::InsertingTransaction.name();
pub const META_QUALIFIER: &str = "_meta";
pub const META_DOC_ID_COLUMN: &str = "doc_id";
pub const META_SCORE_COLUMN: &str = "score";

/// Whether `column` names a value the engine attaches to each row rather than one its table stores: the row's document identity, its retrieval score, its relation and its creating transaction. A table column of the same name shadows it.
#[must_use]
pub fn is_engine_pseudo_column(column: &str) -> bool {
    matches!(
        column,
        DOC_ID_COLUMN | SCORE_COLUMN | TABLE_OID_COLUMN | XMIN_COLUMN
    )
}

pub fn expr_contains_subquery(expr: &crate::ScalarExpr) -> bool {
    expr.contains_subquery()
}

mod bound_columns;
mod catalog_mutation;
pub mod graph_functions;
mod join_using;
pub mod large_objects;
pub mod table_function_arguments;
mod table_functions;
pub use bound_columns::*;
pub use catalog_mutation::*;
pub use join_using::*;
pub use table_functions::*;

pub mod volatility;

pub mod sets;

pub mod grouping_sets;

pub mod row_count;

pub mod windows;

pub mod effects;

pub mod partition;

pub mod scalar_projection;
pub mod source_filters;

pub mod join_predicates;

pub mod cte_names;

pub mod rules;

pub mod cte_validation;

pub mod locking;
pub mod table_locks;

pub fn doc_id_value(doc_id: uqa_core::DocId) -> Result<Value, SQLError> {
    i64::try_from(doc_id).map(Value::Int).map_err(|_| {
        SQLError::TypeMismatch(format!("document id {doc_id} exceeds the SQL BIGINT range"))
    })
}

use crate::SQLError;
use uqa_core::Value;

pub use projection::query_plan_output_columns;

pub use projection::{select_execution_stmt, should_defer_distinct_limit};

pub mod view_rewrite;

pub mod privileges;

pub mod view_privileges;

pub mod retrieval;
pub mod text_indexes;

pub mod mutation_qualifiers;

pub mod referential;

pub mod foreign_keys;
pub mod period;

pub mod conflict;

pub mod returning;

pub mod insert_values;
pub mod mutation_inputs;

pub mod constraint_catalog;

pub mod mutation_patch;

pub mod mutation_privileges;

pub mod generated_values;
pub mod key_identity;
pub mod merge;
pub mod view_mutation;

pub mod mutation_rows;

pub mod graph_commands;

pub mod runtime_scalars;

pub mod portals;

pub mod parameters;
