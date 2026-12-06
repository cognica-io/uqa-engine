//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Regression coverage for SQL text scorer selection.

use std::collections::BTreeMap;

use uqa_core::Value;
use uqa_engine::{Engine, ScoredEntry, ScoringMode};
use uqa_scoring::{sigmoid, BM25Params, BayesianBM25Params};

fn engine() -> Engine {
    let eng = Engine::new();
    eng.sql(
        "CREATE TABLE docs (id INTEGER PRIMARY KEY, body TEXT, authority TEXT)",
        &[],
    )
    .unwrap();
    eng.sql("CREATE INDEX docs_body_gin ON docs USING gin (body)", &[])
        .unwrap();
    eng.sql(
        "INSERT INTO docs (id, body, authority) VALUES \
         (1, 'rust rust rust async runtime', 'unknown'), \
         (2, 'rust language guide', 'unknown'), \
         (3, 'python language guide', 'unknown')",
        &[],
    )
    .unwrap();
    eng.sql(
        "CREATE TABLE doc_meta (doc_id INTEGER PRIMARY KEY, category TEXT)",
        &[],
    )
    .unwrap();
    eng.sql(
        "INSERT INTO doc_meta (doc_id, category) VALUES \
         (1, 'systems'), (2, 'language'), (3, 'language')",
        &[],
    )
    .unwrap();
    eng
}

fn score_map(entries: Vec<ScoredEntry>) -> BTreeMap<i64, f64> {
    entries
        .into_iter()
        .map(|entry| (entry.doc_id as i64, entry.score))
        .collect()
}

fn sql_score_map(eng: &Engine, predicate: &str) -> BTreeMap<i64, f64> {
    let result = eng
        .sql(
            &format!("SELECT id, _score FROM docs WHERE {predicate}"),
            &[],
        )
        .unwrap();
    result
        .rows
        .iter()
        .map(|row| {
            let id = match row.get("id") {
                Some(Value::Int(id)) => *id,
                other => panic!("expected integer id, got {other:?}"),
            };
            let score = match row.get("_score") {
                Some(Value::Float(score)) => *score,
                other => panic!("expected float _score, got {other:?}"),
            };
            (id, score)
        })
        .collect()
}

fn assert_scores_match(got: &BTreeMap<i64, f64>, expected: &BTreeMap<i64, f64>) {
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        expected.keys().collect::<Vec<_>>()
    );
    for (id, got_score) in got {
        let expected_score = expected.get(id).expect("same keys");
        assert!(
            (got_score - expected_score).abs() < 1e-12,
            "doc {id}: got {got_score}, expected {expected_score}"
        );
    }
}

fn projected_score_map(eng: &Engine, sql: &str) -> BTreeMap<i64, f64> {
    let result = eng.sql(sql, &[]).unwrap();
    assert!(
        result
            .rows
            .iter()
            .all(|row| row.keys().all(|column| !column.contains('\0'))),
        "internal score provenance leaked into SQL output: {:?}",
        result.rows
    );
    result
        .rows
        .iter()
        .map(|row| {
            let id = match row.get("id") {
                Some(Value::Int(id)) => *id,
                other => panic!("expected integer id, got {other:?}"),
            };
            let score = match row.get("score") {
                Some(Value::Float(score)) => *score,
                other => panic!("expected float score, got {other:?}"),
            };
            (id, score)
        })
        .collect()
}

#[test]
fn text_match_uses_bm25_scores() {
    let eng = engine();
    let sql = sql_score_map(&eng, "text_match(body, 'rust')");
    let bm25 = score_map(
        eng.search(
            "docs",
            "body",
            "rust",
            &ScoringMode::BM25(BM25Params::default()),
            usize::MAX,
        )
        .unwrap(),
    );
    let bayesian = score_map(
        eng.search(
            "docs",
            "body",
            "rust",
            &ScoringMode::BayesianBM25(BayesianBM25Params::default()),
            usize::MAX,
        )
        .unwrap(),
    );

    assert_scores_match(&sql, &bm25);
    assert_ne!(bm25, bayesian, "test corpus must distinguish the scorers");
}

#[test]
fn duplicate_text_terms_preserve_their_additive_score_effect() {
    let eng = engine();
    let single = sql_score_map(&eng, "text_match(body, 'rust')");
    let duplicate = sql_score_map(
        &eng,
        "text_match(body, 'rust') AND text_match(body, 'rust')",
    );

    assert_eq!(
        single.keys().collect::<Vec<_>>(),
        duplicate.keys().collect::<Vec<_>>()
    );
    for (id, score) in single {
        let duplicate_score = duplicate.get(&id).expect("same matching documents");
        assert!(
            (duplicate_score - score * 2.0).abs() < 1e-12,
            "doc {id}: duplicate term score {duplicate_score} did not preserve 2 * {score}"
        );
    }
}

#[test]
fn bayesian_match_uses_bayesian_bm25_scores() {
    let eng = engine();
    let sql = sql_score_map(&eng, "bayesian_match(body, 'rust')");
    let bm25 = score_map(
        eng.search_with_scoring_mode(
            "docs",
            "body",
            "rust",
            uqa_sql::retrieval::TextScoringMode::BM25,
            usize::MAX,
        )
        .unwrap(),
    );
    let bayesian = score_map(
        eng.search_with_scoring_mode(
            "docs",
            "body",
            "rust",
            uqa_sql::retrieval::TextScoringMode::BayesianBM25,
            usize::MAX,
        )
        .unwrap(),
    );

    assert_scores_match(&sql, &bayesian);
    assert_ne!(bm25, bayesian, "test corpus must distinguish the scorers");
}

#[test]
fn bayesian_match_with_neutral_prior_uses_bayesian_base_scores() {
    let eng = engine();
    let sql = sql_score_map(
        &eng,
        "bayesian_match_with_prior(body, 'rust', authority, 'authority')",
    );
    let bayesian = score_map(
        eng.search_with_scoring_mode(
            "docs",
            "body",
            "rust",
            uqa_sql::retrieval::TextScoringMode::BayesianBM25,
            usize::MAX,
        )
        .unwrap(),
    );

    assert_scores_match(&sql, &bayesian);
}

#[test]
fn staged_retrieval_shorthand_uses_bm25_text_match_scores() {
    let eng = engine();
    let sql = sql_score_map(&eng, "staged_retrieval(body, 'rust', 10)");
    let bm25 = score_map(
        eng.search(
            "docs",
            "body",
            "rust",
            &ScoringMode::BM25(BM25Params::default()),
            usize::MAX,
        )
        .unwrap(),
    );

    assert_scores_match(&sql, &bm25);
}

#[test]
fn probabilistic_fusion_rejects_raw_text_match_scores() {
    let eng = engine();
    let err = eng
        .sql(
            "SELECT id FROM docs \
             WHERE fuse_log_odds(text_match(body, 'rust'), bayesian_match(body, 'rust'))",
            &[],
        )
        .unwrap_err()
        .to_string();

    assert!(err.contains("probability-valued"), "{err}");
    assert!(err.contains("text_match"), "{err}");
    assert!(err.contains("bayesian_match"), "{err}");
}

#[test]
fn score_projection_requires_a_score_bearing_retrieval_context() {
    let eng = engine();
    for sql in [
        "SELECT score_bm25(body, 'rust') FROM docs",
        "SELECT score_bm25(body, 'rust') FROM docs WHERE id = 1",
        "SELECT score_bayesian_bm25(body, 'rust') FROM docs WHERE body IS NOT NULL",
    ] {
        let error = eng
            .sql(sql, &[])
            .expect_err("an unexecuted scorer must not be represented as a zero score");
        assert!(error.to_string().contains("score-bearing"), "{error}");
    }
}

#[test]
fn score_projection_accepts_executed_retrieval_and_hybrid_rows() {
    let eng = engine();
    let bm25 = sql_score_map(&eng, "text_match(body, 'rust')");
    let projected = projected_score_map(
        &eng,
        "SELECT id, score_bm25(body, 'rust') AS score \
         FROM docs WHERE text_match(body, 'rust') ORDER BY id",
    );
    assert_scores_match(&projected, &bm25);

    let hybrid = projected_score_map(
        &eng,
        "SELECT id, score_bm25(body, 'rust') AS score \
         FROM docs WHERE text_match(body, 'rust') AND id = 1",
    );
    assert_eq!(hybrid.len(), 1);
    assert_eq!(hybrid.get(&1), bm25.get(&1));

    let bayesian = sql_score_map(&eng, "bayesian_match(body, 'rust')");
    let projected_bayesian = projected_score_map(
        &eng,
        "SELECT id, score_bayesian_bm25(body, 'rust') AS score \
         FROM docs WHERE bayesian_match(body, 'rust') ORDER BY id",
    );
    assert_scores_match(&projected_bayesian, &bayesian);
}

#[test]
fn score_provenance_survives_derived_tables_and_joins() {
    let eng = engine();
    let expected = sql_score_map(&eng, "text_match(body, 'rust')");
    let derived = projected_score_map(
        &eng,
        "SELECT hit.id AS id, score_bm25(hit.body, 'rust') AS score \
         FROM (SELECT id, body FROM docs WHERE text_match(body, 'rust')) AS hit \
         ORDER BY hit.id",
    );
    assert_scores_match(&derived, &expected);

    let posterior = sql_score_map(&eng, "bayesian_match(body, 'rust')");
    for source in [
        "SELECT id, body FROM docs WHERE bayesian_match(body, 'rust')",
        "WITH hits AS MATERIALIZED (SELECT id, body FROM docs WHERE bayesian_match(body, 'rust')) SELECT id, body FROM hits",
    ] {
        let sql = format!(
            "SELECT hit.id AS id, score_bayesian_bm25(hit.body, 'rust') AS score FROM ({source}) AS hit"
        );
        assert_scores_match(&projected_score_map(&eng, &sql), &posterior);
    }

    let joined = projected_score_map(
        &eng,
        "SELECT d.id AS id, score_bm25(d.body, 'rust') AS score \
         FROM docs AS d JOIN doc_meta AS m ON d.id = m.doc_id \
         WHERE text_match(d.body, 'rust') ORDER BY d.id",
    );
    assert_scores_match(&joined, &expected);

    eng.sql(
        "CREATE VIEW scored_docs AS SELECT id, body FROM docs WHERE text_match(body, 'rust')",
        &[],
    )
    .unwrap();
    for body in [
        "SELECT DISTINCT id, body FROM docs WHERE text_match(body, 'rust')",
        "SELECT DISTINCT id, body FROM scored_docs",
        "SELECT DISTINCT id, body FROM (SELECT id, body FROM scored_docs) AS nested",
        "WITH hits AS (SELECT id, body FROM docs WHERE text_match(body, 'rust')) SELECT DISTINCT id, body FROM hits",
        "WITH hits AS MATERIALIZED (SELECT id, body FROM docs WHERE text_match(body, 'rust')) SELECT DISTINCT id, body FROM hits",
        "WITH hits AS NOT MATERIALIZED (SELECT id, body FROM docs WHERE text_match(body, 'rust')) SELECT DISTINCT id, body FROM hits",
        "SELECT DISTINCT d.id, d.body FROM docs AS d JOIN doc_meta AS m ON d.id = m.doc_id WHERE text_match(d.body, 'rust')",
    ] {
        let sql = format!(
            "SELECT hit.id AS id, score_bm25(hit.body, 'rust') AS score FROM ({body}) AS hit ORDER BY hit.id"
        );
        assert_scores_match(&projected_score_map(&eng, &sql), &expected);
    }
    for materialization in ["MATERIALIZED", "NOT MATERIALIZED"] {
        let sql = format!(
            "WITH hits AS {materialization} (SELECT id, body FROM scored_docs) \
             SELECT hit.id AS id, score_bm25(hit.body, 'rust') AS score \
             FROM (SELECT DISTINCT id, body FROM hits) AS hit ORDER BY hit.id"
        );
        assert_scores_match(&projected_score_map(&eng, &sql), &expected);
    }
    let lateral = projected_score_map(
        &eng,
        "SELECT d.id AS id, score_bm25(d.body, 'rust') AS score \
         FROM docs AS d CROSS JOIN LATERAL \
         (SELECT * FROM (SELECT DISTINCT d.id) AS nested) AS side \
         WHERE text_match(d.body, 'rust') ORDER BY d.id",
    );
    assert_scores_match(&lateral, &expected);
}

#[test]
fn hidden_score_provenance_does_not_change_distinct_semantics() {
    let eng = engine();
    let result = eng
        .sql(
            "SELECT DISTINCT 'same' AS marker \
             FROM docs WHERE text_match(body, 'rust')",
            &[],
        )
        .unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(
        result.rows[0].get("marker"),
        Some(&Value::Str("same".into()))
    );
    assert!(result.rows[0].keys().all(|column| !column.contains('\0')));
}

#[test]
fn fusion_uses_the_query_specific_evidence_of_a_known_nonmatch() {
    let eng = engine();
    let with_empty = sql_score_map(
        &eng,
        "fuse_log_odds(bayesian_match(body, 'rust'), bayesian_match(body, 'zzzabsent'))",
    );
    let with_unrelated = sql_score_map(
        &eng,
        "fuse_log_odds(bayesian_match(body, 'rust'), bayesian_match(body, 'python'))",
    );

    let rust = sql_score_map(&eng, "bayesian_match(body, 'rust')");
    let python = sql_score_map(&eng, "bayesian_match(body, 'python')");
    // An entirely empty query has posterior R/N everywhere, hence zero evidence.
    assert_scores_match(&with_empty, &rust);
    // Python matches one of the three documents. Its other two posteriors
    // share the remaining mass and both contribute evidence at raw score zero.
    let p0 = (1.0 - python[&3]) / 2.0;
    let zero_evidence = uqa_scoring::logit(p0) - uqa_scoring::logit(1.0 / 3.0);
    assert!(zero_evidence < 0.0);
    for (id, p) in rust {
        let expected = sigmoid(uqa_scoring::logit(p) + zero_evidence);
        assert!((with_unrelated[&id] - expected).abs() < 1e-12);
    }
}

#[test]
fn multi_term_bayesian_calibration_preserves_bm25_ranking() {
    let eng = engine();
    let params = BayesianBM25Params {
        alpha: 1.7,
        beta: 0.8,
        base_rate: 0.08,
        ..BayesianBM25Params::default()
    };
    let bm25 = eng
        .search(
            "docs",
            "body",
            "rust language",
            &ScoringMode::BM25(params.bm25),
            usize::MAX,
        )
        .unwrap();
    let bayesian = eng
        .search(
            "docs",
            "body",
            "rust language",
            &ScoringMode::BayesianBM25(params),
            usize::MAX,
        )
        .unwrap();

    assert_eq!(
        bm25.iter().map(|entry| entry.doc_id).collect::<Vec<_>>(),
        bayesian
            .iter()
            .map(|entry| entry.doc_id)
            .collect::<Vec<_>>()
    );
    for (raw, calibrated) in bm25.iter().zip(&bayesian) {
        // The posterior is Lucene's transform; the corpus prior never
        // enters it (it belongs to fusion).
        let expected = sigmoid(params.alpha * (raw.score - params.beta));
        assert!(
            (calibrated.score - expected).abs() < 1e-12,
            "doc {}: {} != {}",
            raw.doc_id,
            calibrated.score,
            expected
        );
    }
}

#[test]
fn fts_match_calibrates_the_complete_boolean_query_once() {
    let eng = engine();
    let params = BayesianBM25Params {
        alpha: 1.7,
        beta: 0.8,
        base_rate: 0.08,
        ..BayesianBM25Params::default()
    };
    eng.save_scoring_params(
        "docs.body",
        &serde_json::json!({
            "alpha": params.alpha,
            "beta": params.beta,
            "base_rate": params.base_rate,
        })
        .to_string(),
    )
    .unwrap();

    let raw = score_map(
        eng.search(
            "docs",
            "body",
            "rust language",
            &ScoringMode::BM25(params.bm25),
            usize::MAX,
        )
        .unwrap(),
    );
    let raw_doc_2 = raw.get(&2).copied().expect("doc 2 matches both terms");
    let expected = BTreeMap::from([(2, sigmoid(params.alpha * (raw_doc_2 - params.beta)))]);
    let sql = sql_score_map(&eng, "fts_match(body, 'rust AND language')");

    assert_scores_match(&sql, &expected);
}

#[test]
fn estimated_parameters_are_persisted_and_used_by_sql_search() {
    let eng = engine();
    let estimated = eng
        .estimate_scoring_params("docs", "body", 4, 2, 42)
        .unwrap();
    let saved = eng.load_scoring_params("docs.body").unwrap().unwrap();
    let saved: BTreeMap<String, f64> = serde_json::from_str(&saved).unwrap();
    assert_eq!(estimated, saved);

    let params = BayesianBM25Params {
        alpha: estimated["alpha"],
        beta: estimated["beta"],
        base_rate: estimated["base_rate"],
        ..BayesianBM25Params::default()
    };
    let direct = score_map(
        eng.search(
            "docs",
            "body",
            "rust language",
            &ScoringMode::BayesianBM25(params),
            usize::MAX,
        )
        .unwrap(),
    );
    let sql = sql_score_map(&eng, "bayesian_match(body, 'rust language')");
    assert_scores_match(&sql, &direct);
}

#[test]
fn query_calibration_count_is_over_all_rows_and_independent_of_limit_and_filters() {
    let eng = engine();
    eng.sql("INSERT INTO docs (id,body) VALUES (4,NULL)", &[])
        .unwrap();
    let raw = sql_score_map(&eng, "text_match(body, 'rust')");
    for r in [1.0, 2.25] {
        let sql = format!("bayesian_match(body, 'rust', {r})");
        let hits = sql_score_map(&eng, &sql);
        assert_scores_match(
            &hits,
            &sql_score_map(
                &eng,
                &format!("fts_match(body, 'rust', expected_relevant => {r})"),
            ),
        );
        let joint = sql_score_map(&eng, &format!("fts_match(body, 'rust AND language', {r})"));
        assert_eq!(joint.len(), 1);
        let matched = joint[&2];
        let nonmatch = matched / (matched + std::f64::consts::E * (1.0 - matched));
        assert!((matched + 3.0 * nonmatch - r).abs() < 1e-11);
        let filtered = sql_score_map(&eng, &format!("{sql} AND id = 2"));
        assert_eq!(filtered[&2], hits[&2]);
        let limited = projected_score_map(
            &eng,
            &format!(
                "SELECT id, _score AS score FROM docs WHERE {sql} ORDER BY _score DESC LIMIT 1"
            ),
        );
        assert_eq!(limited[&1], hits[&1]);
        let a = 2.0 / (raw[&1] - raw[&2]).abs();
        let c = a * raw[&1] - uqa_scoring::logit(hits[&1]);
        let p0 = sigmoid(-c);
        assert!((hits.values().sum::<f64>() + 2.0 * p0 - r).abs() < 1e-10);
        let report = eng
            .calibration_report_with_count("docs", "body", "rust", &[0, 1, 0, 0], Some(r))
            .unwrap();
        let mass: f64 = report
            .bins
            .iter()
            .map(|bin| bin.avg_predicted * bin.count as f64)
            .sum();
        assert!((mass - r).abs() < 1e-10);
        if r == 1.0 {
            assert_scores_match(&hits, &sql_score_map(&eng, "bayesian_match(body, 'rust')"));
        }
        let named = sql_score_map(
            &eng,
            &format!("bayesian_match(body, 'rust', expected_relevant => {r})"),
        );
        assert_scores_match(&hits, &named);
    }
    assert!(eng.load_scoring_params("docs.body").unwrap().is_none());
    assert!(eng
        .sql(
            "SELECT id FROM docs WHERE bayesian_match(body, 'rust', 5)",
            &[]
        )
        .is_err());
    let all_zero = eng
        .calibration_report("docs", "body", "absent", &[0, 0, 0, 0])
        .unwrap();
    assert!((all_zero.brier - 0.25_f64.powi(2)).abs() < 1e-12);
}

#[test]
fn query_calibration_replaces_legacy_estimates_and_respects_an_explicit_field_model() {
    let eng = engine();
    let default = sql_score_map(&eng, "bayesian_match(body, 'rust')");
    eng.save_scoring_params(
        "docs.body",
        r#"{"alpha":100.0,"beta":0.0,"estimated_doc_count":3}"#,
    )
    .unwrap();
    assert_scores_match(
        &default,
        &sql_score_map(&eng, "bayesian_match(body, 'rust')"),
    );
    eng.save_scoring_params("docs.body", r#"{"alpha":100.0,"beta":0.0}"#)
        .unwrap();
    assert_ne!(default, sql_score_map(&eng, "bayesian_match(body, 'rust')"));
    assert_scores_match(
        &default,
        &sql_score_map(&eng, "bayesian_match(body, 'rust', 1)"),
    );
}

#[test]
fn query_calibration_population_and_assumptions_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("query-model.sqlite");
    {
        let db = Engine::open(&path).unwrap();
        db.sql("CREATE TABLE docs(id INTEGER PRIMARY KEY,body TEXT); CREATE INDEX docs_body ON docs USING gin(body)",&[]).unwrap();
        assert!(sql_score_map(&db, "bayesian_match(body,'abc')").is_empty());
        db.sql("INSERT INTO docs VALUES(1,'abc abc')", &[]).unwrap();
        assert!(db
            .sql(
                "SELECT _score FROM docs WHERE bayesian_match(body,'abc')",
                &[]
            )
            .is_err());
        for predicate in ["fts_match(body,'abc')", "bayesian_match(body,'abc')"] {
            for projection in ["id", "*", "(SELECT 1)"] {
                let sql =
                    format!("SELECT {projection} FROM docs WHERE {predicate} AND length(body) > 0");
                assert_eq!(db.sql(&sql, &[]).unwrap().rows.len(), 1);
            }
            for projection in [
                "_score",
                "_meta.score",
                "(SELECT docs._score)",
                "score_bayesian_bm25(body,'abc')",
            ] {
                let sql = format!("SELECT {projection} FROM docs WHERE {predicate}");
                assert!(db
                    .sql(&sql, &[])
                    .unwrap_err()
                    .to_string()
                    .contains("expected_relevant"));
            }
            let counts = db
                .sql(
                    &format!("SELECT count(*) AS n FROM docs WHERE {predicate}"),
                    &[],
                )
                .unwrap();
            assert_eq!(counts.rows[0].get("n"), Some(&Value::Int(1)));
            assert!(db
                .sql(
                    &format!(
                        "SELECT count(*) FILTER (WHERE _score > 0) FROM docs WHERE {predicate}"
                    ),
                    &[]
                )
                .is_err());
        }
        assert!((sql_score_map(&db, "bayesian_match(body,'abc',0.25)")[&1] - 0.25).abs() < 1e-13);
        assert!((sql_score_map(&db, "fts_match(body,'abc',0.25)")[&1] - 0.25).abs() < 1e-13);
        assert!(db
            .sql("SELECT id FROM docs WHERE fts_match(body,'abc',2)", &[])
            .is_err());
        assert!(db
            .sql(
                "SELECT count(*) FROM docs WHERE bayesian_match(body,'abc',2)",
                &[]
            )
            .is_err());
        db.sql("INSERT INTO docs VALUES(2,NULL),(3,'xyz')", &[])
            .unwrap();
        let full = sql_score_map(&db, "bayesian_match(body,'abc')");
        db.sql("BEGIN; INSERT INTO docs VALUES(4,'abc xyz')", &[])
            .unwrap();
        let pending = sql_score_map(&db, "bayesian_match(body,'abc')");
        assert_ne!(full[&1], pending[&1]);
        db.rollback().unwrap();
        assert_scores_match(&full, &sql_score_map(&db, "bayesian_match(body,'abc')"));
        assert!(db.load_scoring_params("docs.body").unwrap().is_none());
    }
    let db = Engine::open(&path).unwrap();
    let model = db
        .scoring_params_for_query("docs", "body", "abc", None)
        .unwrap();
    assert_eq!(model.base_rate, 1.0 / 3.0);
    let hits = sql_score_map(&db, "bayesian_match(body,'abc')");
    assert!((hits[&1] + 2.0 * model.calibrate_raw_value(0.0) - 1.0).abs() < 1e-12);
}

#[test]
fn learned_field_models_retain_their_observation_metadata() {
    let eng = engine();
    let estimated = eng
        .estimate_scoring_params("docs", "body", 8, 2, 42)
        .unwrap();
    eng.update_scoring_params("docs", "body", 12.0, 0).unwrap();
    let saved: BTreeMap<String, f64> =
        serde_json::from_str(&eng.load_scoring_params("docs.body").unwrap().unwrap()).unwrap();
    for key in [
        "estimated_doc_count",
        "calibration_tokens",
        "beta_slope",
        "sigma_slope",
    ] {
        assert_eq!(saved[key], estimated[key]);
    }
    assert!(saved["alpha"] > 0.0 && saved["alpha"].is_finite());
}
