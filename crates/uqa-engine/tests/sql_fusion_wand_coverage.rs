//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL fusion and WAND coverage.

use std::collections::BTreeMap;

use uqa_core::Value;
use uqa_engine::{Engine, ScoringMode};
use uqa_fusion::{BayesianEvidenceFusion, RobustPositiveEvidencePool};
use uqa_scoring::{BayesianBM25Params, EvidenceLogit};
use uqa_sql::SQLParam;

fn engine() -> Engine {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE TABLE docs (id SERIAL PRIMARY KEY, content TEXT)",
            &[],
        )
        .unwrap();
    engine
        .sql("CREATE INDEX idx_docs_gin ON docs USING gin (content)", &[])
        .unwrap();
    engine
        .sql(
            "INSERT INTO docs (content) VALUES \
             ('machine learning algorithms'), \
             ('deep learning neural networks'), \
             ('database indexing structures')",
            &[],
        )
        .unwrap();
    engine
}

fn hybrid_engine() -> Engine {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE TABLE messages (\
             id SERIAL PRIMARY KEY, \
             content TEXT, \
             kind TEXT NOT NULL DEFAULT 'chat', \
             embedding VECTOR(2))",
            &[],
        )
        .unwrap();
    engine
        .sql(
            "CREATE INDEX idx_messages_gin ON messages USING gin (content)",
            &[],
        )
        .unwrap();
    engine
        .sql(
            "INSERT INTO messages (content, kind, embedding) VALUES \
             ('machine learning algorithms', 'chat', ARRAY[0.9, 0.1]), \
             ('deep learning neural networks', 'image', ARRAY[0.8, 0.2]), \
             ('database indexing structures', 'chat', ARRAY[0.1, 0.9])",
            &[],
        )
        .unwrap();
    engine
}

#[test]
fn test_positive_evidence_pool_fusion_with_limit() {
    let result = engine()
        .sql(
            "SELECT * FROM docs WHERE \
             pool_positive_evidence(bayesian_match(content, 'learning'), \
             bayesian_match(content, 'algorithms')) LIMIT 1",
            &[],
        )
        .unwrap();
    assert!(result.rows.len() <= 1);
}

#[test]
fn test_fusion_result_scores() {
    let result = engine()
        .sql(
            "SELECT content, _score FROM docs WHERE \
             pool_positive_evidence(bayesian_match(content, 'learning'), \
             bayesian_match(content, 'algorithms'))",
            &[],
        )
        .unwrap();
    assert_ne!(result.rows.len(), 0);
    for row in result.rows {
        match row.get("_score") {
            Some(Value::Float(score)) => assert!(*score > 0.0 && *score < 1.0),
            other => panic!("missing _score: {other:?}"),
        }
    }
}

#[test]
fn test_positive_evidence_pool_fusion_with_default_alpha_and_filter() {
    let engine = hybrid_engine();

    let result = engine
        .sql(
            "SELECT kind, _score FROM messages WHERE \
             pool_positive_evidence(\
                 bayesian_match(content, 'learning'), \
                 knn_match(embedding, ARRAY[0.9, 0.1], 3)\
             ) AND kind = 'chat' \
             ORDER BY _score DESC \
             LIMIT 3",
            &[],
        )
        .unwrap();

    assert_ne!(result.rows.len(), 0);
    for row in result.rows {
        assert_eq!(row.get("kind"), Some(&Value::Str("chat".into())));
        match row.get("_score") {
            Some(Value::Float(score)) => assert!(*score > 0.0 && *score < 1.0),
            other => panic!("missing _score: {other:?}"),
        }
    }
}

#[test]
fn test_positive_evidence_pool_fusion_inside_derived_table() {
    let result = hybrid_engine()
        .sql(
            "SELECT id, _score FROM (\
               SELECT id, _score FROM messages WHERE \
               pool_positive_evidence(\
                   bayesian_match(content, 'learning'), \
                   knn_match(embedding, ARRAY[0.9, 0.1], 3)\
               ) AND kind = 'chat'\
             ) hits \
             ORDER BY _score DESC \
             LIMIT 2",
            &[],
        )
        .unwrap();

    assert_ne!(result.rows.len(), 0);
    for row in result.rows {
        match row.get("_score") {
            Some(Value::Float(score)) => assert!(*score > 0.0 && *score < 1.0),
            other => panic!("missing _score: {other:?}"),
        }
    }
}

#[test]
fn test_positive_evidence_pool_fusion_inside_union_branch() {
    let result = hybrid_engine()
        .sql(
            "SELECT source, id, _score FROM (\
               SELECT 'a' AS source, id, _score FROM messages WHERE \
               pool_positive_evidence(\
                   bayesian_match(content, 'learning'), \
                   knn_match(embedding, ARRAY[0.9, 0.1], 3)\
               ) AND kind = 'chat' \
               UNION ALL \
               SELECT 'b' AS source, id, _score FROM messages WHERE \
               pool_positive_evidence(\
                   bayesian_match(content, 'indexing'), \
                   knn_match(embedding, ARRAY[0.1, 0.9], 3)\
               ) AND kind = 'chat'\
             ) hits \
             ORDER BY _score DESC \
             LIMIT 4",
            &[],
        )
        .unwrap();

    assert_ne!(result.rows.len(), 0);
    let sources: Vec<_> = result
        .rows
        .iter()
        .filter_map(|row| row.get("source"))
        .collect();
    assert!(sources.contains(&&Value::Str("a".into())));
    assert!(sources.contains(&&Value::Str("b".into())));
}

#[test]
fn test_positive_evidence_pool_fusion_preserves_parameter_projection_inside_union_branch() {
    let result = hybrid_engine()
        .sql(
            "SELECT source, id, _score FROM (\
               SELECT $1 AS source, id, _score FROM messages WHERE \
               pool_positive_evidence(\
                   bayesian_match(content, 'learning'), \
                   knn_match(embedding, ARRAY[0.9, 0.1], 3)\
               ) AND kind = 'chat' \
               UNION ALL \
               SELECT $2 AS source, id, _score FROM messages WHERE \
               pool_positive_evidence(\
                   bayesian_match(content, 'indexing'), \
                   knn_match(embedding, ARRAY[0.1, 0.9], 3)\
               ) AND kind = 'chat'\
             ) hits \
             ORDER BY _score DESC \
             LIMIT 4",
            &[
                SQLParam::scalar(Value::Str("a".into())),
                SQLParam::scalar(Value::Str("b".into())),
            ],
        )
        .unwrap();

    assert_ne!(result.rows.len(), 0);
    let sources: Vec<_> = result
        .rows
        .iter()
        .filter_map(|row| row.get("source"))
        .collect();
    assert!(sources.contains(&&Value::Str("a".into())));
    assert!(sources.contains(&&Value::Str("b".into())));
}

#[test]
fn test_positive_evidence_pool_fusion_preserves_every_multi_union_batch_branch() {
    let result = hybrid_engine()
        .sql(
            "SELECT 0 AS query_index, id, _score FROM (\
               SELECT id, _score FROM messages WHERE \
               pool_positive_evidence(\
                   bayesian_match(content, $1), \
                   knn_match(embedding, $2, 3)\
               ) AND kind = 'chat' ORDER BY _score DESC LIMIT 1\
             ) q0 \
             UNION ALL \
             SELECT 1 AS query_index, id, _score FROM (\
               SELECT id, _score FROM messages WHERE \
               pool_positive_evidence(\
                   bayesian_match(content, $3), \
                   knn_match(embedding, $4, 3)\
               ) AND kind = 'chat' ORDER BY _score DESC LIMIT 1\
             ) q1 \
             UNION ALL \
             SELECT 2 AS query_index, id, _score FROM (\
               SELECT id, _score FROM messages WHERE \
               pool_positive_evidence(\
                   bayesian_match(content, $5), \
                   knn_match(embedding, $6, 3)\
               ) AND kind = 'chat' ORDER BY _score DESC LIMIT 1\
             ) q2 \
             UNION ALL \
             SELECT 3 AS query_index, id, _score FROM (\
               SELECT id, _score FROM messages WHERE \
               pool_positive_evidence(\
                   bayesian_match(content, $7), \
                   knn_match(embedding, $8, 3)\
               ) AND kind = 'chat' ORDER BY _score DESC LIMIT 1\
             ) q3",
            &[
                SQLParam::scalar(Value::Str("learning".into())),
                SQLParam::vector(vec![0.9, 0.1]),
                SQLParam::scalar(Value::Str("indexing".into())),
                SQLParam::vector(vec![0.1, 0.9]),
                SQLParam::scalar(Value::Str("learning".into())),
                SQLParam::vector(vec![0.9, 0.1]),
                SQLParam::scalar(Value::Str("indexing".into())),
                SQLParam::vector(vec![0.1, 0.9]),
            ],
        )
        .unwrap();

    let mut query_indices = result
        .rows
        .iter()
        .map(|row| match row.get("query_index") {
            Some(Value::Int(value)) => *value,
            other => panic!("unexpected query_index: {other:?}"),
        })
        .collect::<Vec<_>>();
    query_indices.sort_unstable();
    assert_eq!(query_indices, vec![0, 1, 2, 3]);
}

#[test]
fn test_positive_evidence_pool_fusion_inside_join_filter() {
    let engine = setup_positive_evidence_pool_join_filter_engine();

    let single_table = engine
        .sql(
            "SELECT doc_id, _score FROM doc_chunks \
             WHERE pool_positive_evidence(\
                 bayesian_match(content, 'learning'), \
                 knn_match(embedding, ARRAY[0.9, 0.1], 3)\
             ) \
             ORDER BY _score DESC \
             LIMIT 3",
            &[],
        )
        .unwrap();
    assert_ne!(single_table.rows.len(), 0);

    let plain_join = engine
        .sql(
            "SELECT c.doc_id AS doc_id, d.public_id AS public_id \
             FROM doc_chunks c \
             JOIN docs d ON d.public_id = c.doc_id \
             ORDER BY c.doc_id",
            &[],
        )
        .unwrap();
    assert_eq!(plain_join.rows.len(), 2);

    let derived_join = engine
        .sql(
            "SELECT hits.doc_id AS doc_id, d.public_id AS public_id, hits._score AS _score \
             FROM (\
               SELECT doc_id, _score FROM doc_chunks \
               WHERE pool_positive_evidence(\
                   bayesian_match(content, 'learning'), \
                   knn_match(embedding, ARRAY[0.9, 0.1], 3)\
               )\
             ) hits \
             JOIN docs d ON d.public_id = hits.doc_id \
             ORDER BY hits._score DESC \
             LIMIT 3",
            &[],
        )
        .unwrap();
    assert_ne!(derived_join.rows.len(), 0);

    let result = engine
        .sql(
            "SELECT d.attached_message_id AS attached_message_id, _score \
             FROM doc_chunks c \
             JOIN docs d ON d.public_id = c.doc_id \
             WHERE pool_positive_evidence(\
                 bayesian_match(c.content, 'learning'), \
                 knn_match(c.embedding, ARRAY[0.9, 0.1], 3)\
             ) \
             ORDER BY _score DESC \
             LIMIT 3",
            &[],
        )
        .unwrap();

    assert_ne!(result.rows.len(), 0);
    assert_eq!(
        result.rows[0].get("attached_message_id"),
        Some(&Value::Str("msg-1".into()))
    );
    match result.rows[0].get("_score") {
        Some(Value::Float(score)) => assert!(*score > 0.0 && *score < 1.0),
        other => panic!("missing _score: {other:?}"),
    }
}

fn setup_positive_evidence_pool_join_filter_engine() -> Engine {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE TABLE docs (\
             public_id TEXT PRIMARY KEY, \
             attached_message_id TEXT NOT NULL)",
            &[],
        )
        .unwrap();
    engine
        .sql(
            "CREATE TABLE doc_chunks (\
             id SERIAL PRIMARY KEY, \
             doc_id TEXT NOT NULL, \
             content TEXT, \
             embedding VECTOR(2))",
            &[],
        )
        .unwrap();
    engine
        .sql(
            "CREATE INDEX idx_doc_chunks_gin ON doc_chunks USING gin (content)",
            &[],
        )
        .unwrap();
    engine
        .sql(
            "INSERT INTO docs (public_id, attached_message_id) VALUES \
             ('doc-1', 'msg-1'), \
             ('doc-2', 'msg-2')",
            &[],
        )
        .unwrap();
    engine
        .sql(
            "INSERT INTO doc_chunks (doc_id, content, embedding) VALUES \
             ('doc-1', 'machine learning notes', ARRAY[0.9, 0.1]), \
             ('doc-2', 'database indexing notes', ARRAY[0.1, 0.9])",
            &[],
        )
        .unwrap();
    engine
}

#[test]
fn test_positive_evidence_pool_with_gating_relu() {
    let result = engine()
        .sql(
            "SELECT * FROM docs WHERE \
             pool_positive_evidence(bayesian_match(content, 'learning'), \
             bayesian_match(content, 'algorithms'), 0.5, 'relu')",
            &[],
        )
        .unwrap();
    assert_ne!(result.rows.len(), 0);
}

#[test]
fn test_positive_evidence_pool_with_gating_swish() {
    let result = engine()
        .sql(
            "SELECT * FROM docs WHERE \
             pool_positive_evidence(bayesian_match(content, 'learning'), \
             bayesian_match(content, 'algorithms'), 'swish')",
            &[],
        )
        .unwrap();
    assert_ne!(result.rows.len(), 0);
}

/// Derive the lexical oracle directly from the raw scores and reference table.
fn evidence_calibration(
    engine: &Engine,
    table: &str,
    field: &str,
    query: &str,
) -> (BayesianBM25Params, BTreeMap<u64, f64>) {
    let rows = engine
        .search(table, field, query, &ScoringMode::default(), usize::MAX)
        .unwrap();
    let params = uqa_scoring::query_calibration::fit_query_bm25(
        engine.document_count(table).unwrap(),
        1.0,
        |visit| {
            for row in &rows {
                visit(row.score);
            }
            Ok::<_, std::convert::Infallible>(())
        },
    )
    .unwrap();
    let model = params.evidence_params();
    (
        params,
        rows.into_iter()
            .map(|row| (row.doc_id, model.calibrate_raw_value(row.score)))
            .collect(),
    )
}

#[test]
fn test_positive_evidence_pool_fuses_prior_free_evidence_with_the_prior_once() {
    let engine = engine();
    let result = engine
        .sql(
            "SELECT id, _score FROM docs WHERE \
             pool_positive_evidence(bayesian_match(content, 'learning'), \
             bayesian_match(content, 'algorithms'))",
            &[],
        )
        .unwrap();
    let (params, learning) = evidence_calibration(&engine, "docs", "content", "learning");
    let (_, algorithms) = evidence_calibration(&engine, "docs", "content", "algorithms");
    let mut fusion = RobustPositiveEvidencePool::new(0.5).unwrap();
    if params.base_rate > 0.0 {
        fusion = fusion.with_base_rate(params.base_rate).unwrap();
    }

    for row in result.rows {
        let doc_id = match row.get("id") {
            Some(Value::Int(value)) => *value as u64,
            other => panic!("expected integer id, got {other:?}"),
        };
        let score = match row.get("_score") {
            Some(Value::Float(value)) => *value,
            other => panic!("expected float score, got {other:?}"),
        };
        let expected = fusion.fuse_sparse(&[
            learning.get(&doc_id).copied(),
            algorithms.get(&doc_id).copied(),
        ]);
        assert!((score - expected).abs() < 1e-12, "doc {doc_id}");
    }
}

#[test]
fn exact_bayesian_fusion_adds_signed_evidence_and_one_explicit_prior() {
    let engine = engine();
    let result = engine
        .sql(
            "SELECT id, _score FROM docs WHERE \
             fuse_bayesian_evidence(\
                 bayesian_match(content, 'learning'), \
                 bayesian_match(content, 'algorithms'), \
                 base_rate => 0.1)",
            &[],
        )
        .unwrap();
    let (a, learning) = evidence_calibration(&engine, "docs", "content", "learning");
    let (b, algorithms) = evidence_calibration(&engine, "docs", "content", "algorithms");
    let fusion = BayesianEvidenceFusion::new(0.1).unwrap();

    for row in result.rows {
        let doc_id = match row.get("id") {
            Some(Value::Int(value)) => *value as u64,
            other => panic!("expected integer id, got {other:?}"),
        };
        let score = match row.get("_score") {
            Some(Value::Float(value)) => *value,
            other => panic!("expected float score, got {other:?}"),
        };
        let evidence: Vec<_> = [(&learning, a), (&algorithms, b)]
            .into_iter()
            .map(|(hits, params)| {
                hits.get(&doc_id)
                    .copied()
                    .unwrap_or_else(|| params.evidence_params().calibrate_raw_value(0.0))
            })
            .map(|probability| EvidenceLogit::from_prior_free_probability(probability).unwrap())
            .collect();
        let expected = fusion.fuse(&evidence).unwrap().value();
        assert!((score - expected).abs() < 1e-12, "doc {doc_id}");
    }
}

#[test]
fn uninformative_vector_evidence_adds_no_membership_bonus() {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE TABLE neutral_vectors (\
                id SERIAL PRIMARY KEY, content TEXT, embedding VECTOR(2))",
            &[],
        )
        .unwrap();
    engine
        .sql(
            "CREATE INDEX neutral_vectors_gin ON neutral_vectors USING gin (content)",
            &[],
        )
        .unwrap();
    engine
        .sql(
            "INSERT INTO neutral_vectors (content, embedding) VALUES \
             ('machine learning', ARRAY[1.0, 0.0]), \
             ('database indexing', ARRAY[1.0, 0.0]), \
             ('deep learning', ARRAY[1.0, 0.0])",
            &[],
        )
        .unwrap();

    let (params, text_evidence) =
        evidence_calibration(&engine, "neutral_vectors", "content", "learning");
    let result = engine
        .sql(
            "SELECT id, _score FROM neutral_vectors WHERE \
             fuse_bayesian_evidence(\
                 bayesian_match(content, 'learning'), \
                 calibrated_vector_match(embedding, ARRAY[1.0, 0.0], 3), \
                 base_rate => 0.1) \
             ORDER BY id",
            &[],
        )
        .unwrap();
    assert_eq!(result.rows.len(), 3);

    for row in result.rows {
        let doc_id = match row.get("id") {
            Some(Value::Int(value)) => *value as u64,
            other => panic!("expected integer id, got {other:?}"),
        };
        let actual = match row.get("_score") {
            Some(Value::Float(value)) => *value,
            other => panic!("expected float score, got {other:?}"),
        };
        let evidence = text_evidence
            .get(&doc_id)
            .copied()
            .unwrap_or_else(|| params.evidence_params().calibrate_raw_value(0.0));
        let expected = uqa_scoring::sigmoid(uqa_scoring::logit(0.1) + uqa_scoring::logit(evidence));
        assert!((actual - expected).abs() < 1e-12, "doc {doc_id}");
    }
}

#[test]
fn test_positive_evidence_pool_weights_and_bounds_follow_signal_reordering() {
    let engine = engine();
    let result = engine
        .sql(
            "SELECT id, _score FROM docs WHERE \
             pool_positive_evidence(bayesian_match(content, 'learning'), \
             bayesian_match(content, 'algorithms'), \
             weights => ARRAY[0.8, 0.2], \
             logit_min => ARRAY[-4.0, -1.0], \
             logit_max => ARRAY[4.0, 3.0])",
            &[],
        )
        .unwrap();
    let (params, learning) = evidence_calibration(&engine, "docs", "content", "learning");
    let (_, algorithms) = evidence_calibration(&engine, "docs", "content", "algorithms");
    let mut fusion = RobustPositiveEvidencePool::new(0.5).unwrap();
    if params.base_rate > 0.0 {
        fusion = fusion.with_base_rate(params.base_rate).unwrap();
    }
    let weights = [0.8, 0.2];
    let minimums = [-4.0, -1.0];
    let maximums = [4.0, 3.0];

    for row in result.rows {
        let doc_id = match row.get("id") {
            Some(Value::Int(value)) => *value as u64,
            other => panic!("expected integer id, got {other:?}"),
        };
        let score = match row.get("_score") {
            Some(Value::Float(value)) => *value,
            other => panic!("expected float score, got {other:?}"),
        };
        let probabilities = [
            learning.get(&doc_id).copied(),
            algorithms.get(&doc_id).copied(),
        ];
        let expected = fusion
            .fuse_configured(
                &probabilities,
                Some(&weights),
                Some(&minimums),
                Some(&maximums),
            )
            .unwrap();
        assert!((score - expected).abs() < 1e-12, "doc {doc_id}");
    }
}
