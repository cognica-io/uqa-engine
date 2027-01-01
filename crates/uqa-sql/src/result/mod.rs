//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Result rows returned by `Engine::sql`.

pub use uqa_sql_types::result::*;
mod binary;
mod labels;
mod serialization;
pub(crate) use serialization::encode_fields;
mod text;
pub use binary::select_postgres_binary_input;
pub use binary::validate_type as select_postgres_binary_output;
pub use binary::{
    format_postgres_binary_with_catalog_and_control, read_postgres_binary_with_control,
};
pub(crate) use labels::render_value;
pub use labels::{render_binding_values, render_result_enum_labels};
pub use serialization::{encode_postgres_row_with_control, ResultFormat};
pub use text::format_postgres_text_with_catalog_and_control;
pub use text::{
    format_postgres_text, format_postgres_text_with_catalog, format_postgres_text_with_control,
};

/// Direction of a planned scan or a scrollable query request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PhysicalScanDirection {
    #[default]
    Forward,
    Backward,
}

impl PhysicalScanDirection {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Forward => "Forward",
            Self::Backward => "Backward",
        }
    }
}

pub mod completion;
pub mod explain;
pub mod vector;

/// Execution measurements supplied to EXPLAIN rendering.
pub struct ExplainAnalysis {
    pub io: uqa_core::io_usage::IOUsage,
    pub io_timing: bool,
    pub vector_searches: vector::ExplainVectorSearches,
    pub node_executions: uqa_core::memory::BudgetedVec<explain::ExplainNodeExecution>,
    pub elapsed: std::time::Duration,
    pub root: explain::ExplainNodeMetrics,
    pub initializers: Option<explain::InitPlanMetrics>,
    pub join_metrics: Option<uqa_core::memory::Produced<Vec<explain::JoinMetrics>>>,
    pub affected_rows: u64,
    pub serialization: explain::ExplainSerializationMetrics,
}

impl ExplainAnalysis {
    /// The direct table reader of the explained statement. Nested queries have their own readers.
    pub fn direct_scan(&self) -> Option<&explain::ExplainNodeExecution> {
        self.node_executions
            .iter()
            .find(|node| node.plan_input == Some(explain::MeasuredInput::Direct))
    }

    /// A scan filter belongs to its scan even when a Limit or Sort wraps the input.
    pub fn output_metrics(&self) -> explain::ExplainNodeMetrics {
        explain::ExplainNodeMetrics {
            rows_removed_by_filter: None,
            ..self.root
        }
    }
}

/// Structured physical-plan output captured before execution. Method-specific properties are rendered by the owning planner; execution only carries this diagnostic result to the renderer.
#[derive(Debug, Default)]
pub struct ExplainPhysicalPlan {
    /// Local relation access selected before opening the physical source.
    pub scan: Option<explain::RelationScan>,
    /// Each physical join and relation referenced by the query block.
    pub join_inputs: Option<uqa_core::memory::Produced<Vec<explain::JoinInput>>>,
    /// VERBOSE output expressions for a Result without a physical scan.
    pub result_output: Option<uqa_core::memory::Produced<Vec<String>>>,
    pub nodes: Vec<explain::ExplainValue>,
    pub estimate: Option<explain::ExplainPlanEstimate>,
    /// Query and source costs captured together under their original CTE scopes.
    pub estimates: Vec<explain::ExplainNodeEstimate>,
    /// Nondefault planning parameters captured from the invoking session before execution.
    pub settings: Vec<(&'static str, String)>,
    /// Time spent producing this invocation's optimized plan and physical metadata.
    pub planning_elapsed: Option<std::time::Duration>,
    pub planning: Option<explain::ExplainPlanningMetrics>,
}
