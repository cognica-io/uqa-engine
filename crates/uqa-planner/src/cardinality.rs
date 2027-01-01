//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cardinality estimation for SQL predicates and cross-paradigm operator trees.
//!
//! The relational and operator-tree surfaces share configuration and statistics,
//! but remain separate estimator modules. Results guide planner costs; they are
//! heuristic estimates rather than query-correctness values or universal bounds.

#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;

use uqa_core::{IndexStats, Predicate, Value};
use uqa_operators::{
    DeepFusionLayer, GraphPatternIR, MultiStageCutoff, OperatorTree, ProbBoolMode,
    TemporalFilterIR, VertexConstraint,
};
use uqa_sql::ast::{BinaryOp, Expr};

pub mod analyze;
mod ast_helpers;
mod index_pages;
pub use index_pages::{btree_pages, BTreeSample, HeapEstimate, HeapLayout};
pub(crate) use index_pages::{projected_width, type_width};

/// Heap population at the last statistics publication.
#[derive(Clone, Copy, Debug)]
pub struct HeapSample {
    pub rows: u64,
    pub pages: u32,
    pub visible: u32,
}

/// Shared declarations and the published sample. Reading widths does not request a fresh analysis.
pub struct HeapColumns {
    pub columns:
        uqa_sql::catalog::table_definition::SharedTableDefinition<Vec<uqa_sql::ast::ColumnDef>>,
    pub statistics: ColumnStatistics,
    /// The population published with the relation's physical statistics.
    pub measured: Option<HeapSample>,
    /// Physical owner of the chosen column accelerator, if sampled.
    pub index: Option<ScanIndex>,
}

/// Population at the last publication and physical growth observed since the build.
pub struct ScanIndex {
    pub sample: BTreeSample,
    pub fill: uqa_sql::schema::indexes::options::BTreeFillFactor,
    pub writes: u64,
    pub average_width: Option<u64>,
}
mod config;
mod cross_paradigm;
mod entropy;
mod filter;
mod graph;
mod join;
mod operator;
mod relational;
pub(crate) use relational::scalar_column;
/// PostgreSQL DEFAULT_INEQ_SEL in selfuncs.h for a one-sided bound without a distribution.
pub(crate) const INEQUALITY_SELECTIVITY: f64 = 1.0 / 3.0;
mod rpq_complexity;
mod sampling_rng;
mod stats;

pub use entropy::{column_entropy, entropy_cardinality_lower_bound, mutual_information_estimate};
pub use stats::stored as stored_column_statistics;
pub(crate) use stats::RelationStatsRef;
pub use stats::{
    AccessParadigm, ColumnStatistics, ColumnStatisticsImageReader, ColumnStats, EdgeSample,
    GraphStats, GraphStoreSampler, IndexColumnStatistics, LocalAccessEstimate, RelationStats,
    Selectivity, GRAPH_AVG_DEGREE_DEFAULT, JACCARD_JOIN_SELECTIVITY,
};

use ast_helpers::{column_of, histogram_range_selectivity, literal_of, value_as_f64};

impl ColumnStats {
    /// As in PostgreSQL mergejoinscansel, only the earlier ending input
    /// can stop before its last key. The other child is read to completion.
    pub(crate) fn merge_prefix(&self, other: &Self) -> Option<(f64, f64)> {
        let below = |column: &Self, upper: &Self| {
            histogram_range_selectivity(
                column,
                BinaryOp::LessEqual,
                upper.max_value.as_ref()?,
                false,
            )
        };
        let end = below(self, other)?;
        if end >= below(other, self)? {
            return None;
        }
        let skipped =
            histogram_range_selectivity(self, BinaryOp::Less, other.min_value.as_ref()?, false)?;
        (skipped < end).then_some((skipped, end))
    }
}
use rpq_complexity::rpq_label_count;
use sampling_rng::XorShiftRng;

#[derive(Clone, Default)]
pub struct CardinalityEstimator {
    /// Default selectivity for an unknown predicate.
    pub default_selectivity: f64,
    /// Default selectivity for a `LIKE 'foo%'` style prefix match.
    pub like_selectivity: f64,
    /// Default selectivity for an inequality predicate with no histogram.
    pub range_selectivity: f64,
    /// Per-column statistics keyed by column name.
    pub column_stats: ColumnStatistics,
    /// Optional graph statistics used by traversal and pattern heuristics.
    pub graph_stats: Option<GraphStats>,
    /// Optional graph store sampler for random-walk pattern estimates.
    pub graph_store: Option<Arc<dyn GraphStoreSampler>>,
}

#[cfg(test)]
mod tests;
