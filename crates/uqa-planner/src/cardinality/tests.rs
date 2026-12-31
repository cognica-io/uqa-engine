//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use uqa_operators::{EdgePatternIR, VertexPatternIR};

mod memory;

#[test]
fn histogram_bounds_share_strict_and_inclusive_mass_with_index_predicates() {
    use uqa_core::RangeEnd;
    let column = ColumnStats {
        row_count: 96,
        distinct_count: 96,
        histogram: (1..=96).map(Value::Int).collect(),
        ..ColumnStats::default()
    };
    let estimator = CardinalityEstimator::new()
        .with_column_stats(BTreeMap::from([("k".to_owned(), column.clone())]));
    for (bound, op, predicate, expected) in [
        (
            1,
            BinaryOp::Greater,
            Predicate::GreaterThan(Value::Int(1)),
            95,
        ),
        (
            1,
            BinaryOp::LessEqual,
            Predicate::LessThanOrEqual(Value::Int(1)),
            1,
        ),
        (
            96,
            BinaryOp::GreaterEqual,
            Predicate::GreaterThanOrEqual(Value::Int(96)),
            1,
        ),
        (96, BinaryOp::Less, Predicate::LessThan(Value::Int(96)), 95),
        (
            96,
            BinaryOp::Greater,
            Predicate::GreaterThan(Value::Int(96)),
            0,
        ),
        (1, BinaryOp::Less, Predicate::LessThan(Value::Int(1)), 0),
    ] {
        let value = Value::Int(bound);
        let estimate = histogram_range_selectivity(&column, op, &value, false).unwrap();
        assert_eq!((estimate * 96.0).round_ties_even(), f64::from(expected));
        assert_eq!(
            estimate,
            estimator.filter_selectivity("k", &predicate, 96.0)
        );
        assert_eq!(
            Some(estimate),
            histogram_range_selectivity(
                &column,
                op.comparison().unwrap().commuted().binary(),
                &value,
                true
            )
        );
    }
    let interval =
        |low, high| estimator.filter_selectivity("k", &Predicate::Range { low, high }, 96.0);
    assert_eq!(
        interval(
            RangeEnd::Inclusive(Value::Int(1)),
            RangeEnd::Inclusive(Value::Int(96))
        ),
        1.0
    );
    assert_eq!(
        (interval(
            RangeEnd::Exclusive(Value::Int(1)),
            RangeEnd::Exclusive(Value::Int(96))
        ) * 96.0)
            .round_ties_even(),
        94.0
    );
}

#[test]
fn histogram_interpolation_accounts_for_nulls_and_frequent_values_once() {
    let column = ColumnStats {
        row_count: 100,
        null_count: 20,
        distinct_count: 22,
        mcv_values: vec![Value::Int(4)],
        mcv_frequencies: vec![0.2],
        histogram: vec![Value::Int(0), Value::Int(10), Value::Int(20)],
        ..ColumnStats::default()
    };
    let below =
        histogram_range_selectivity(&column, BinaryOp::LessEqual, &Value::Int(15), false).unwrap();
    let above =
        histogram_range_selectivity(&column, BinaryOp::Greater, &Value::Int(15), false).unwrap();
    assert!((below - 0.65).abs() < 1e-12);
    assert!((above - 0.15).abs() < 1e-12);
}

fn col(name: &str) -> Expr {
    Expr::Column(name.into())
}

fn eq(name: &str, v: i64) -> Expr {
    Expr::Binary {
        op: BinaryOp::Equal,
        lhs: Box::new(col(name)),
        rhs: Box::new(Expr::Literal(Value::Int(v))),
    }
}

#[test]
fn equality_uses_distinct_count() {
    let stats = RelationStats::new(1000).with_column(
        "user_id",
        ColumnStats {
            distinct_count: 250,
            row_count: 1000,
            ..Default::default()
        },
    );
    let est = CardinalityEstimator::new();
    let sel = est.selectivity(&eq("user_id", 7), &stats).raw();
    assert!((sel - (1.0 / 250.0)).abs() < 1e-9);
    assert_eq!(est.estimate_rows(&eq("user_id", 7), &stats), 4);
}

#[test]
fn analyzed_membership_keeps_column_statistics() {
    let stats = RelationStats::new(1000).with_column(
        "id",
        ColumnStats {
            distinct_count: 250,
            row_count: 1000,
            ..Default::default()
        },
    );
    for (negated, expected) in [(false, 2.0 / 250.0), (true, 1.0 - 2.0 / 250.0)] {
        let scalar = uqa_sql::ScalarExpr::InList {
            expr: Box::new(uqa_sql::ScalarExpr::Column("id".into())),
            list: vec![
                uqa_sql::ScalarExpr::Literal(Value::Int(1)),
                uqa_sql::ScalarExpr::Literal(Value::Int(2)),
            ],
            negated,
        };
        let scalar = uqa_sql::bind_type_introspection(
            scalar,
            &uqa_sql::RowSchema::with_types(
                vec!["id".into()],
                vec![Some(uqa_sql::ColumnType::Integer)],
            ),
            &[],
        );
        assert!(matches!(scalar, uqa_sql::ScalarExpr::Func { .. }));
        let actual = CardinalityEstimator::new()
            .scalar_selectivity(&scalar, &stats)
            .raw();
        assert!((actual - expected).abs() < 1e-12, "{scalar:?}: {actual}");
    }
}

#[test]
fn rare_equality_uses_probability_left_after_common_and_null_values() {
    let column = ColumnStats {
        row_count: 10_000,
        distinct_count: 2,
        null_count: 100,
        mcv_values: vec![Value::Int(1)],
        mcv_frequencies: vec![0.9899],
        ..ColumnStats::default()
    };
    let statistics = RelationStats::new(10_000).with_column("bucket", column.clone());
    let estimator = CardinalityEstimator::new().with_column_stats(statistics.columns.clone());
    let expected = 0.0001;
    assert!((estimator.selectivity(&eq("bucket", 2), &statistics).raw() - expected).abs() < 1e-12);
    assert!(
        (estimator.filter_selectivity("bucket", &Predicate::Equals(Value::Int(2)), 10_000.0)
            - expected)
            .abs()
            < 1e-12
    );
    assert_eq!(column.equality_selectivity_for(&Value::Null), 0.0);
    assert!((column.equality_selectivity() - 0.495).abs() < 1e-12);
    let parameter = uqa_sql::ScalarExpr::Binary {
        op: BinaryOp::Equal,
        lhs: Box::new(uqa_sql::ScalarExpr::Column("bucket".into())),
        rhs: Box::new(uqa_sql::ScalarExpr::Param(1)),
    };
    assert!((estimator.scalar_selectivity(&parameter, &statistics).raw() - 0.495).abs() < 1e-12);
}

#[test]
fn and_selectivity_multiplies() {
    let stats = RelationStats::new(1000).with_column(
        "uid",
        ColumnStats {
            distinct_count: 100,
            row_count: 1000,
            ..Default::default()
        },
    );
    let est = CardinalityEstimator::new();
    let pred = Expr::And(vec![eq("uid", 1), eq("uid", 2)]);
    let sel = est.selectivity(&pred, &stats).raw();
    assert!((sel - (0.01 * 0.01)).abs() < 1e-9);
}

#[test]
fn or_selectivity_uses_inclusion_exclusion() {
    let stats = RelationStats::new(1000).with_column(
        "uid",
        ColumnStats {
            distinct_count: 10,
            row_count: 1000,
            ..Default::default()
        },
    );
    let est = CardinalityEstimator::new();
    let pred = Expr::Or(vec![eq("uid", 1), eq("uid", 2)]);
    let sel = est.selectivity(&pred, &stats).raw();
    assert!((sel - 0.19).abs() < 1e-9);
}

#[test]
fn term_uses_doc_freq() {
    let stats = IndexStats::new(1000).with_doc_freq("body", "rust", 42);
    let est = CardinalityEstimator::new();
    let op = OperatorTree::Term {
        query: "rust".into(),
        field: Some("body".into()),
        scoring: None,
        top_k: None,
    };
    assert_eq!(est.estimate(&op, &stats), 42.0);
}

#[test]
fn vector_threshold_uses_continuous_dimension_aware_tail() {
    let low = CardinalityEstimator::vector_selectivity(0.5, 64);
    let high = CardinalityEstimator::vector_selectivity(0.7, 64);
    let higher_dimension = CardinalityEstimator::vector_selectivity(0.5, 256);
    assert!(low > high);
    assert!(low > higher_dimension);
    assert!((CardinalityEstimator::vector_selectivity(0.0, 64) - 0.5).abs() < 1e-6);
    assert_eq!(CardinalityEstimator::vector_selectivity(-1.0, 64), 1.0);
    assert_eq!(CardinalityEstimator::vector_selectivity(1.0, 64), 0.0);
}

#[test]
fn knn_cardinality_cannot_exceed_the_relation() {
    let stats = IndexStats::new(5);
    let estimator = CardinalityEstimator::new();
    let operator = OperatorTree::KNN {
        query_vector: vec![1.0, 0.0],
        k: 10,
        field: "embedding".into(),
    };
    assert_eq!(estimator.estimate(&operator, &stats), 5.0);
}

#[test]
fn vector_join_threshold_uses_the_same_continuous_tail_model() {
    let operand = || OperatorTree::KNN {
        query_vector: vec![1.0; 64],
        k: 20,
        field: "embedding".into(),
    };
    let join = |threshold| OperatorTree::VectorSimilarityJoin {
        left: Box::new(operand()),
        right: Box::new(operand()),
        threshold,
    };
    let mut stats = IndexStats::new(1_000);
    stats.dimensions = 64;
    let estimator = CardinalityEstimator::new();
    let permissive = estimator.estimate(&join(0.3), &stats);
    let selective = estimator.estimate(&join(0.8), &stats);
    stats.dimensions = 256;
    let higher_dimension = estimator.estimate(&join(0.3), &stats);

    assert!(permissive > selective);
    assert!(permissive > higher_dimension);
}

#[test]
fn complement_subtracts_from_n() {
    let stats = IndexStats::new(100).with_doc_freq("body", "x", 30);
    let est = CardinalityEstimator::new();
    let op = OperatorTree::Complement(Box::new(OperatorTree::Term {
        query: "x".into(),
        field: Some("body".into()),
        scoring: None,
        top_k: None,
    }));
    assert!((est.estimate(&op, &stats) - 70.0).abs() < 1e-9);
}

#[test]
fn entropy_lower_bound_clamps_intersection() {
    let mut cols = BTreeMap::new();
    cols.insert(
        "a".to_string(),
        ColumnStats {
            distinct_count: 4,
            row_count: 1000,
            ..Default::default()
        },
    );
    let est = CardinalityEstimator::new().with_column_stats(cols);
    let stats = IndexStats::new(1000);
    let op = OperatorTree::Intersect(vec![
        OperatorTree::Filter {
            field: "a".into(),
            predicate: Predicate::Equals(Value::Int(1)),
            source: None,
        },
        OperatorTree::Filter {
            field: "a".into(),
            predicate: Predicate::Equals(Value::Int(2)),
            source: None,
        },
    ]);
    let result = est.estimate(&op, &stats);
    assert!(result >= 1.0);
}

#[test]
fn label_selectivity_handles_empty_graph() {
    let gs = GraphStats::default();
    assert_eq!(gs.label_selectivity(None), 1.0);
    assert_eq!(gs.label_selectivity(Some("knows")), 1.0);
}

#[test]
fn pattern_match_falls_back_when_no_stats() {
    let est = CardinalityEstimator::new();
    let stats = IndexStats::new(100);
    let pattern = GraphPatternIR {
        vertex_patterns: vec![],
        edge_patterns: vec![],
    };
    let op = OperatorTree::PatternMatch {
        pattern,
        graph: "g".into(),
    };
    let r = est.estimate(&op, &stats);
    assert!(r > 0.0);
}

struct CountingGraphSampler {
    outgoing_calls: Arc<AtomicUsize>,
}

impl GraphStoreSampler for CountingGraphSampler {
    fn vertex_ids(&self) -> Vec<u64> {
        (0..10_001).collect()
    }

    fn outgoing_edges(&self, vid: u64) -> Vec<EdgeSample> {
        self.outgoing_calls.fetch_add(1, Ordering::SeqCst);
        vec![EdgeSample {
            target_id: (vid + 1) % 10_001,
            label: "cites".into(),
        }]
    }

    fn vertex_satisfies(&self, _vid: u64, constraint: &VertexConstraint) -> bool {
        constraint(&uqa_core::Vertex::new(0, "Paper"))
    }
}

#[test]
fn large_pattern_match_uses_the_bound_graph_sampler() {
    let calls = Arc::new(AtomicUsize::new(0));
    let sampler = CountingGraphSampler {
        outgoing_calls: Arc::clone(&calls),
    };
    let graph_stats = GraphStats {
        num_vertices: 10_001,
        num_edges: 10_001,
        avg_out_degree: 1.0,
        graph_name: "citations".into(),
        ..GraphStats::default()
    };
    let estimator = CardinalityEstimator::new()
        .with_graph_stats(graph_stats)
        .with_graph_store(Arc::new(sampler));
    let pattern = GraphPatternIR {
        vertex_patterns: vec![
            VertexPatternIR {
                variable: "a".into(),
                constraints: Vec::new(),
                label: None,
            },
            VertexPatternIR {
                variable: "b".into(),
                constraints: Vec::new(),
                label: None,
            },
        ],
        edge_patterns: vec![EdgePatternIR {
            source_var: "a".into(),
            target_var: "b".into(),
            label: Some("cites".into()),
            constraints: Vec::new(),
        }],
    };
    let result = estimator.estimate(
        &OperatorTree::PatternMatch {
            pattern,
            graph: "citations".into(),
        },
        &IndexStats::new(10_001),
    );

    assert_eq!(calls.load(Ordering::SeqCst), 100);
    assert_eq!(result, 10_001.0);
}
