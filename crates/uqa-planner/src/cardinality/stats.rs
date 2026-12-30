//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relational, graph, and sampling statistics contracts.

use super::{BTreeMap, Value, VertexConstraint};

pub(super) mod columns;
pub mod stored;
pub use columns::{ColumnStatistics, ColumnStatisticsImageReader, IndexColumnStatistics};

/// Jaccard-style selectivity assumed for text-similarity joins when no
/// per-column statistics are available.
pub const JACCARD_JOIN_SELECTIVITY: f64 = 0.05;

/// Fallback average out-degree used by graph traversal cardinality
/// when no [`GraphStats`] is supplied.
pub const GRAPH_AVG_DEGREE_DEFAULT: f64 = 10.0;

/// Physical domain used to produce one relation before relational joins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AccessParadigm {
    #[default]
    Relational,
    Text,
    Vector,
    Graph,
    Hybrid,
    CrossParadigm,
    Model,
}

/// Cardinality and work estimate for a relation-local access predicate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalAccessEstimate {
    pub output_rows: f64,
    pub cost: f64,
    pub paradigm: AccessParadigm,
}

// ---------------------------------------------------------------------
// Graph statistics
// ---------------------------------------------------------------------

/// Graph-level statistics for heuristic cardinality estimation.
#[derive(Debug, Clone, Default)]
pub struct GraphStats {
    pub num_vertices: u64,
    pub num_edges: u64,
    pub label_counts: BTreeMap<String, u64>,
    pub avg_out_degree: f64,
    pub degree_distribution: BTreeMap<u64, u64>,
    pub min_timestamp: Option<f64>,
    pub max_timestamp: Option<f64>,
    pub graph_name: String,
    pub vertex_label_counts: BTreeMap<String, u64>,
    pub label_degree_map: BTreeMap<String, f64>,
}

impl GraphStats {
    /// Fraction of edges matching `label`. `None` is the wildcard label
    /// (full edge population).
    pub fn label_selectivity(&self, label: Option<&str>) -> f64 {
        match label {
            None => 1.0,
            Some(_) if self.num_edges == 0 => 1.0,
            Some(name) => {
                let c = self.label_counts.get(name).copied().unwrap_or(0);
                c as f64 / self.num_edges as f64
            }
        }
    }

    /// Edge density `|E| / |V|^2`.
    pub fn edge_density(&self) -> f64 {
        if self.num_vertices <= 1 {
            return 0.0;
        }
        let nv = self.num_vertices as f64;
        self.num_edges as f64 / (nv * nv)
    }
}

// ---------------------------------------------------------------------
// Random-walk sampler trait used by `_sample_graph_cardinality`.
// ---------------------------------------------------------------------

/// One outgoing edge surfaced by a [`GraphStoreSampler`].
pub struct EdgeSample {
    pub target_id: u64,
    pub label: String,
}

/// Minimal graph-store interface exposing the vertex, adjacency, and edge
/// snapshots required by the sampler.
pub trait GraphStoreSampler: Send + Sync {
    /// IDs of every vertex in the store.
    fn vertex_ids(&self) -> Vec<u64>;

    /// Outgoing edges from `vid`.
    fn outgoing_edges(&self, vid: u64) -> Vec<EdgeSample>;

    /// Apply a vertex-constraint callback so the sampler can keep vertex
    /// storage behind the store implementation.
    fn vertex_satisfies(&self, vid: u64, constraint: &VertexConstraint) -> bool;
}

// ---------------------------------------------------------------------
// Per-column statistics (used by both AST-Expr and operator surfaces).
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ColumnStats {
    pub distinct_count: u64,
    pub null_count: u64,
    pub min_value: Option<Value>,
    pub max_value: Option<Value>,
    pub row_count: u64,
    /// Sample population row count for a preserved prior distribution when `row_count == 0` after an empty-sample `ANALYZE`.
    pub distribution_row_count: Option<u64>,
    /// Non-null population average storage width in bytes (`pg_statistic.stawidth`), when collected by `ANALYZE`.
    pub avg_width: Option<i32>,
    /// Population provenance (`Some(true)` = inheritance/partition tree, `Some(false)` = local table only, `None` = legacy/unknown provenance).
    pub inherited: Option<bool>,
    /// `PostgreSQL` 18 `stadistinct` estimate computed from the analyzed sample and estimated population size (`pg_statistic.stadistinct`).
    pub pg_stadistinct: Option<f32>,
    /// Rank correlation of retained values with their physical sample order.
    pub correlation: Option<f32>,
    /// Equi-depth histogram bucket boundaries over the non-MCV residual population, sorted ascending.
    /// `b+1` boundaries describe `b` buckets.
    pub histogram: Vec<Value>,
    /// Most-common values, descending by frequency.
    pub mcv_values: Vec<Value>,
    pub mcv_frequencies: Vec<f64>,
    /// Local-only (`stainherit = false`) statistics for an ordinary inheritance parent whose primary distribution is `inherited = true`.
    pub local_stats: Option<Box<ColumnStats>>,
}

impl ColumnStats {
    /// Row count of the population represented by this distribution (`distribution_row_count` when preserving a prior distribution after an empty sample, otherwise `row_count`).
    pub fn effective_distribution_row_count(&self) -> u64 {
        self.distribution_row_count.unwrap_or(self.row_count)
    }

    /// Default selectivity of an equality predicate over this column.
    pub fn equality_selectivity(&self) -> f64 {
        self.equality_for_population(None, self.effective_distribution_row_count())
    }

    pub fn non_null_fraction(&self) -> f64 {
        let rows = self.effective_distribution_row_count();
        if rows == 0 {
            1.0
        } else {
            (1.0 - self.null_count as f64 / rows as f64).clamp(0.0, 1.0)
        }
    }

    /// An equality constant outside the MCV list shares only its remaining probability mass.
    pub fn equality_selectivity_for(&self, value: &Value) -> f64 {
        self.equality_for_population(Some(value), self.effective_distribution_row_count())
    }

    /// Negative stadistinct describes a fraction of the current population.
    /// MCV frequencies and null fractions still describe the sampled rows.
    pub(crate) fn distinct_for_population(&self, rows: u64) -> u64 {
        match self.pg_stadistinct {
            Some(ratio) if ratio < 0.0 => {
                (f64::from(-ratio) * rows as f64).round_ties_even() as u64
            }
            _ => self.distinct_count,
        }
        .max(1)
    }

    pub(super) fn equality_for_population(&self, value: Option<&Value>, rows: u64) -> f64 {
        let distinct = self.distinct_for_population(rows);
        let Some(value) = value else {
            return self.non_null_fraction() / distinct as f64;
        };
        if matches!(value, Value::Null) {
            return 0.0;
        }
        if let Some(frequency) = self.matches_mcv(value) {
            return frequency.clamp(0.0, 1.0);
        }
        let remaining =
            (self.non_null_fraction() - self.mcv_frequencies.iter().sum::<f64>()).max(0.0);
        let distinct = distinct.saturating_sub(self.mcv_values.len() as u64).max(1);
        let selectivity = remaining / distinct as f64;
        self.mcv_frequencies
            .iter()
            .copied()
            .reduce(f64::min)
            .map_or(selectivity, |least_common| selectivity.min(least_common))
            .clamp(0.0, 1.0)
    }

    pub fn matches_mcv(&self, value: &Value) -> Option<f64> {
        for (mcv, freq) in self.mcv_values.iter().zip(self.mcv_frequencies.iter()) {
            if mcv == value {
                return Some(*freq);
            }
        }
        None
    }
}

#[derive(Debug, Clone, Default)]
pub struct RelationStats {
    pub row_count: u64,
    pub columns: ColumnStatistics,
}

/// A costing observation over columns retained by the relation's owner.
#[derive(Clone, Copy)]
pub(crate) struct RelationStatsRef<'a> {
    pub row_count: u64,
    pub columns: &'a ColumnStatistics,
}

impl RelationStatsRef<'_> {
    pub fn column(&self, name: &str) -> Option<&ColumnStats> {
        self.columns.get(name)
    }
}

impl RelationStats {
    pub fn new(row_count: u64) -> Self {
        Self {
            row_count,
            columns: ColumnStatistics::default(),
        }
    }

    pub fn with_column(mut self, name: impl Into<String>, stats: ColumnStats) -> Self {
        self.columns.insert(name.into(), stats);
        self
    }

    pub fn column(&self, name: &str) -> Option<&ColumnStats> {
        self.columns.get(name)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Selectivity(pub f64);

impl Selectivity {
    pub fn clamp(self) -> Self {
        Self(self.0.clamp(0.0, 1.0))
    }

    pub fn raw(self) -> f64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_null_fraction_and_selectivity_use_preserved_distribution_row_count() {
        let preserved = ColumnStats {
            row_count: 0,
            distribution_row_count: Some(10),
            null_count: 8,
            distinct_count: 2,
            ..ColumnStats::default()
        };
        assert!((preserved.non_null_fraction() - 0.2).abs() < 1e-12);
        assert!((preserved.equality_selectivity_for(&Value::Int(1)) - 0.1).abs() < 1e-12);

        let empty = ColumnStats {
            row_count: 0,
            distribution_row_count: None,
            null_count: 0,
            distinct_count: 0,
            ..ColumnStats::default()
        };
        assert_eq!(empty.non_null_fraction(), 1.0);
    }
}
