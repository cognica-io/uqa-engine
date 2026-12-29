//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{IVFIndex, MemoryVectorIndex, VectorIndex};

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}");
}

#[test]
fn tensor_population_replacement_retention_and_clear() {
    let control = StorageReadControl::with_limit(1 << 20);
    let mut index = MemoryVectorIndex::new(2);
    let query = &[0.0, 1.0];
    assert_eq!(index.background_moments(query, &control).unwrap(), None);
    assert!(index.background_moments(&[1.0], &control).is_err());
    assert!(index
        .background_moments(&[f32::NAN, 0.0], &control)
        .is_err());
    index
        .add_many(1, vec![vec![3.0, 4.0], vec![0.0, 0.0]])
        .unwrap();
    index.add(2, vec![0.0, f32::MAX]).unwrap();
    let snapshot = index.snapshot_with_control(&control).unwrap();
    let before = index.background_moments(query, &control).unwrap().unwrap();
    assert_eq!(before.vector_count, 3);
    close(before.mean_cosine, 0.6);
    assert_eq!(before.second_moment, VectorSecondMoment::Unavailable);
    index.add(1, vec![0.0, -f32::from_bits(1)]).unwrap();
    close(
        index
            .background_moments(query, &control)
            .unwrap()
            .unwrap()
            .mean_cosine,
        0.0,
    );
    index.delete(2).unwrap();
    let after = index.background_moments(query, &control).unwrap().unwrap();
    assert_eq!(after.second_moment, VectorSecondMoment::Exact(1.0));
    close(after.mean_cosine, -1.0);
    index.clear().unwrap();
    assert_eq!(index.background_moments(query, &control).unwrap(), None);
    assert_eq!(
        snapshot.background_moments(query, &control).unwrap(),
        Some(before)
    );
}

#[test]
fn directional_energy_and_mean_survive_changes_to_the_centroid_population() {
    let mut index = IVFIndex::with_params(2, 1, 1, 2);
    let control = StorageReadControl::with_limit(1 << 20);
    let read = |index: &IVFIndex, query: [f32; 2]| {
        index.background_moments(&query, &control).unwrap().unwrap()
    };
    index.add(1, vec![3.0, 4.0]).unwrap();
    index.add(2, vec![3.0, -4.0]).unwrap();
    let axial = read(&index, [1.0, 0.0]);
    let transverse = read(&index, [0.0, 1.0]);
    close(axial.mean_cosine, 0.6);
    close(transverse.mean_cosine, 0.0);
    let directional = |moments: VectorBackgroundMoments| match moments.second_moment {
        VectorSecondMoment::IVFDirectional(value) => value,
        other => panic!("unexpected second moment {other:?}"),
    };
    close(directional(axial), 0.36);
    close(directional(transverse), 0.64);
    index
        .add_many(2, vec![vec![0.0, 9.0], vec![0.0, 0.0]])
        .unwrap();
    let changed = read(&index, [0.0, 1.0]);
    close(changed.mean_cosine, 0.6);
    close(directional(changed), 1.64 / 3.0);
    index.delete(1).unwrap();
    close(read(&index, [0.0, 1.0]).mean_cosine, 0.5);
    index.train().unwrap();
    close(read(&index, [0.0, 1.0]).mean_cosine, 0.5);
    assert_eq!(
        read(&index, [0.0, 0.0]).second_moment,
        VectorSecondMoment::Exact(0.0)
    );
}

#[test]
fn sparse_sources_change_only_selected_ordinals_and_keep_the_original_boundary() {
    use crate::vector_index::SelectedVectorRead;
    let control = StorageReadControl::with_limit(1 << 20);
    let snapshot = |index: &MemoryVectorIndex| {
        index
            .snapshot_with_control(&control)
            .unwrap()
            .vector_read_snapshot(&control)
            .unwrap()
            .unwrap()
    };
    let mut base = MemoryVectorIndex::new(2);
    base.add_many(1, vec![vec![1., 0.], vec![0., 1.]]).unwrap();
    base.add(2, vec![-1., 0.]).unwrap();
    base.add(3, vec![1., 0.]).unwrap();
    let mut replacement = MemoryVectorIndex::new(2);
    replacement.add(1, vec![0., -1.]).unwrap();
    replacement.add(3, vec![-1., 0.]).unwrap();
    let selected = SelectedVectorRead::capture(
        Some(snapshot(&base)),
        2,
        [(1, Some(snapshot(&replacement))), (2, None)],
        &control,
    )
    .unwrap();
    base.clear().unwrap();
    replacement.clear().unwrap();
    for query in [[1., 0.], [0., -1.]] {
        let result = selected
            .unit_vector_sum(&control)
            .unwrap()
            .moments(2, &query, &control)
            .unwrap()
            .unwrap();
        assert_eq!(result.vector_count, 2);
        close(result.mean_cosine, 0.5);
    }
}

#[test]
fn durable_sum_rebases_and_rejects_invalid_counts_and_coordinates() {
    let control = StorageReadControl::with_limit(1 << 20);
    let build = |vectors: &[[f32; 2]]| {
        let mut sum = SharedUnitSum::default();
        for vector in vectors {
            sum.edit(2, control.memory()).unwrap().insert(vector);
        }
        SharedUnitSum::decode(&sum.encode(&control).unwrap(), &control).unwrap()
    };
    let before = build(&[[1., 0.], [0., 1.]]);
    let after = build(&[[1., 0.]]);
    let current = build(&[[-1., 0.], [0., 1.], [0., -1.]]);
    let merged = SharedUnitSum::merge(&before, &after, &current)
        .unwrap()
        .unwrap();
    let result = merged.moments(2, &[1., 0.], &control).unwrap().unwrap();
    assert_eq!(result.vector_count, 2);
    close(result.mean_cosine, -0.5);
    assert!(merged.moments(3, &[1., 0., 0.], &control).is_err());
    let mut bytes = before.encode(&control).unwrap();
    assert!(SharedUnitSum::decode(&bytes[1..], &control).is_err());
    bytes[8..16].copy_from_slice(&f64::NAN.to_be_bytes());
    assert!(SharedUnitSum::decode(&bytes, &control).is_err());
    bytes[..8].fill(0);
    assert!(SharedUnitSum::decode(&bytes, &control).is_err());
}
