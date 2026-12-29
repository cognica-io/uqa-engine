//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Query execution state and physical plan construction.

pub mod scope;
pub use scope::CTEScope;

pub mod binding;
mod deferred;
pub mod diagnostics;
pub mod measurement;
pub mod notice_queue;
pub mod runtime;
pub use notice_queue::NoticeQueue;

pub mod ordering;
pub mod projection;
pub mod row_at_a_time;

pub type PhysicalProjection = (crate::ProjectionTarget, crate::ScalarExpr);
pub type OutputColumnMapping = (String, crate::ScalarExpr);

fn copy_names(
    names: &[String],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<Vec<String>>, uqa_sql::SQLError> {
    let mut output = uqa_core::memory::ProductionVec::new(*control);
    for name in names {
        output.push_produced(control.copy_text(name)?)?;
    }
    Ok(output.finish()?)
}

pub mod routine_invocation;
pub mod set_projection;
pub mod table_functions;

pub mod expression;

pub mod recheck_source;
pub mod relational;

pub mod cursor;
pub mod output;

pub mod catalog_expression;

pub mod cypher;
pub mod graph_effects;
pub mod retrieval;

pub mod scalar_projection;
pub mod source_projection;

pub mod locking;

pub mod document_changes;
pub mod document_projection;
pub mod exact_lookup;
pub mod generated;
pub(crate) mod index_candidates;
pub use index_candidates::{SelectedIdCursor, SelectedIds};
pub mod indexed_filter;
pub(crate) mod key_candidates;
pub mod local_table;
pub mod scored_input;
mod shared_rows;
pub mod table_read;
pub mod table_snapshot;

pub mod collection;
pub mod consumer;

pub mod cte;

pub(crate) mod initialization;
pub mod privileges;
pub(crate) mod row_security;

pub mod table_sources;

pub mod sources;

pub mod block;

pub mod statement;

pub mod graph_lifecycle;

pub mod large_objects;
pub mod model_training;
pub mod scalar_functions;
pub mod vector_calibration;

pub mod prepared;
pub mod subqueries;
