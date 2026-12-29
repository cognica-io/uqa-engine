//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{providers::compare_full_and_incremental_restores, Engine};
use crate::tests::providers::Provider;
use uqa_core::{DocId, DocSet, ScoredEntry};

fn ranked(matches: Vec<ScoredEntry>) -> Vec<(DocId, f64)> {
    matches
        .into_iter()
        .map(|hit| (hit.doc_id, hit.score))
        .collect()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn canonical_vectors_and_filtered_search_follow_restored_replacements(
    #[case] provider: Provider,
    #[values(None, Some("ivf"), Some("hnsw"), Some("diskann"))] method: Option<&str>,
) {
    let observe = |db: &Engine| {
        let specs = db.vector_field_specs("items").unwrap();
        assert_eq!(specs.len(), 1);
        let spec = &specs[0];
        assert_eq!(spec.field, "v");
        assert_eq!(spec.dimensions, 2);
        assert_eq!(
            spec.index.access_method(),
            method.unwrap_or_else(|| uqa_storage::VectorIndexSpec::BruteForce.access_method())
        );
        assert_eq!(spec.index.is_exact(), method.is_none());
        let values = [1, 2, 3, 4].map(|id| {
            let tensor = db.get_document_vectors("items", "v", id).unwrap();
            assert_eq!(
                db.get_vector("items", "v", id).unwrap().as_ref(),
                tensor.first()
            );
            tensor
        });
        assert_eq!(db.get_vector("items", "v", DocId::MAX).unwrap(), None);
        assert!(db
            .get_document_vectors("items", "v", DocId::MAX)
            .unwrap()
            .is_empty());
        let allowed = [4, 3, 3, 2, DocId::MAX];
        let query = [1.0, 0.0];
        let matches = ranked(
            db.knn_search_filtered_by_ids("items", "v", query, 2, allowed)
                .unwrap(),
        );
        assert_eq!(
            ranked(
                db.knn_search_filtered(
                    "items",
                    "v",
                    query,
                    2,
                    &DocSet::from_unsorted(allowed.to_vec())
                )
                .unwrap()
            ),
            matches
        );
        assert!(db
            .knn_search_filtered_by_ids("items", "v", query, 0, allowed)
            .unwrap()
            .is_empty());
        assert!(db
            .knn_search_filtered_by_ids("items", "v", query, 2, [])
            .unwrap()
            .is_empty());
        assert!(db
            .knn_search_filtered_by_ids("items", "v", [1.0], 2, allowed)
            .is_err());
        assert!(db
            .knn_search_filtered_by_ids("items", "v", [f32::NAN, 0.0], 2, allowed)
            .is_err());
        let moments = db
            .vector_background_moments("items", "v", &query)
            .unwrap()
            .unwrap();
        assert!(db
            .vector_background_moments("items", "v", &[f32::NAN, 0.0])
            .is_err());
        assert!(db.vector_background_moments("items", "v", &[1.0]).is_err());
        let perpendicular = db
            .vector_background_moments("items", "v", &[0.0, 1.0])
            .unwrap()
            .unwrap();
        assert_eq!(perpendicular.vector_count, moments.vector_count);
        let zero = db
            .vector_background_moments("items", "v", &[0.0, 0.0])
            .unwrap()
            .unwrap();
        assert_eq!(zero.mean_cosine, 0.0);
        assert_eq!(
            zero.second_moment,
            uqa_storage::VectorSecondMoment::Exact(0.0)
        );
        (values, matches, moments, perpendicular)
    };
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE items(id int PRIMARY KEY,v tensor(2));
                INSERT INTO items VALUES (1,ARRAY[ARRAY[4.0,0.0]]),(2,ARRAY[ARRAY[-3.0,0.0]]),(3,ARRAY[ARRAY[-5.0,0.0],ARRAY[0.0,6.0]])",&[]).unwrap();
            if let Some(method) = method {
                db.sql(
                    &format!("CREATE INDEX by_vector ON items USING {method} (v)"),
                    &[],
                )
                .unwrap();
            }
        },
        |db| {
            db.sql(
                "UPDATE items SET v=ARRAY[ARRAY[3.0,0.0],ARRAY[0.0,2.0]] WHERE id=1;
                DELETE FROM items WHERE id=2;
                INSERT INTO items VALUES(4,ARRAY[ARRAY[0.0,7.0],ARRAY[8.0,0.0]])",
                &[],
            )
            .unwrap();
        },
        observe,
    );
    assert_eq!(before.2.vector_count, 4);
    assert_eq!(before.2.mean_cosine, -0.25);
    assert_eq!(before.3.mean_cosine, 0.25);
    assert_eq!(after.2.vector_count, 6);
    assert_eq!(after.2.mean_cosine, 1.0 / 6.0);
    assert_eq!(after.3.mean_cosine, 0.5);
    assert_eq!(before.0[0], [vec![4.0, 0.0]]);
    assert_eq!(before.0[1], [vec![-3.0, 0.0]]);
    assert_eq!(before.0[2], [vec![-5.0, 0.0], vec![0.0, 6.0]]);
    assert!(before.0[3].is_empty());
    assert_eq!(before.1, [(3, 0.0), (2, -1.0)]);
    assert_eq!(after.0[0], [vec![3.0, 0.0], vec![0.0, 2.0]]);
    assert!(after.0[1].is_empty());
    assert_eq!(after.0[2], before.0[2]);
    assert_eq!(after.0[3], [vec![0.0, 7.0], vec![8.0, 0.0]]);
    assert_eq!(after.1, [(4, 1.0), (3, 0.0)]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn trained_ivf_cells_and_cosine_moments_follow_restored_tensors(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE cells(id int PRIMARY KEY,v tensor(2));
            INSERT INTO cells VALUES (1,ARRAY[ARRAY[1.0,0.0]]),(2,ARRAY[ARRAY[0.0,1.0]]),(3,ARRAY[ARRAY[0.0,0.0]]);
            CREATE INDEX by_cell ON cells USING ivf (v) WITH (lists=1,probes=1,train_threshold=1)",&[]).unwrap();
        },
        |db| {
            db.sql(
                "UPDATE cells SET v=ARRAY[ARRAY[-1.0,0.0],ARRAY[0.0,1.0]] WHERE id=1;
            DELETE FROM cells WHERE id=2;
            INSERT INTO cells VALUES (4,ARRAY[ARRAY[-1.0,0.0]])",
                &[],
            )
            .unwrap();
        },
        |db| {
            [[1., 0.], [0., 1.]].map(|q| {
                db.vector_background_moments("cells", "v", &q)
                    .unwrap()
                    .unwrap()
            })
        },
    );
    for (pair, count, x, y) in [(before, 3, 1. / 3., 1. / 3.), (after, 4, -0.5, 0.25)] {
        let [along, across] = pair.map(|value| {
            assert_eq!(value.vector_count, count);
            let uqa_storage::VectorSecondMoment::IVFDirectional(second) = value.second_moment
            else {
                panic!("missing trained projection {value:?}");
            };
            assert!((value.mean_cosine.powi(2)..=1.0).contains(&second));
            second
        });
        assert_eq!((pair[0].mean_cosine, pair[1].mean_cosine), (x, y));
        let nonzero = count - 1;
        assert!((along + across - nonzero as f64 / count as f64).abs() < 1e-12);
    }
}
