//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lifecycle transport covers every table-owned physical family, including opaque retrieval payloads.

use super::*;
use rusqlite::{params_from_iter, types::Value as SQLValue};
use uqa_storage::{
    mvcc::{CommittedRecordSnapshot, RecordWrite, VersionedPersistence},
    read_control::StorageReadControl,
};
use uqa_storage_sqlite::{
    mvcc::native::{
        NativeColumnType, NativeRecord, NativeRecordFamily as Family, NativeRecordOwner,
    },
    SQLiteRecordStore,
};

pub(in crate::mvcc) fn families() -> impl Iterator<Item = Family> {
    // IVF guard tombstones retain their old identities and have no transferable row payload.
    Family::all().filter(|family| {
        *family != Family::VectorGuards && family.layout().columns.contains(&"table_name")
    })
}

fn ivf_guard(generation: u8, field: &str, control: &StorageReadControl) -> NativeRecord {
    use rusqlite::types::ValueRef;
    NativeRecord::encode(
        Family::VectorGuards,
        NativeRecordOwner::Object {
            identity: [1; 16],
            generation: [generation; 16],
        },
        &[
            ValueRef::Text(b"public.docs"),
            ValueRef::Text(field.as_bytes()),
            ValueRef::Integer(1),
        ],
        control,
    )
    .unwrap()
}

pub(in crate::mvcc) fn assert_ivf_guard_history(
    before: &dyn CommittedRecordSnapshot,
    after: &dyn CommittedRecordSnapshot,
    control: &StorageReadControl,
) {
    let guard = ivf_guard(1, "n", control);
    let original = before.get(guard.key(), control).unwrap().unwrap();
    let retained = after.get(guard.key(), control).unwrap().unwrap();
    assert!(original.value().is_none());
    assert!(retained.value().is_none());
    assert_eq!(original.sequence(), retained.sequence());
    for (generation, field) in [(2, "n"), (1, "renamed")] {
        assert!(after
            .get(ivf_guard(generation, field, control).key(), control)
            .unwrap()
            .is_none());
    }
}

pub(in crate::mvcc) fn rows(
    connection: &ManagedConnection,
    family: Family,
    table: &str,
) -> Vec<Vec<SQLValue>> {
    let layout = family.layout();
    connection
        .with_physical(|sqlite| {
            let columns = layout
                .columns
                .iter()
                .map(|column| format!("\"{column}\""))
                .collect::<Vec<_>>()
                .join(",");
            let mut statement = sqlite.prepare(&format!(
                "SELECT {columns} FROM {} WHERE table_name = ?1 ORDER BY {columns}",
                layout.table
            ))?;
            let rows = statement
                .query_map([table], |row| {
                    (0..layout.columns.len())
                        .map(|slot| row.get(slot))
                        .collect::<rusqlite::Result<Vec<SQLValue>>>()
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap()
}

pub(in crate::mvcc) fn seed_missing_families(connection: &ManagedConnection) {
    // Parent markers precede child rows. Opaque payloads exercise transport, not search/index algorithm acceptance.
    let mut ordered: Vec<_> = families().collect();
    ordered.sort_by_key(|family| match family {
        Family::IVFIndexes | Family::HNSWIndexes | Family::BtreeIndexes => 0,
        Family::HNSWNodes | Family::IVFCentroids => 1,
        _ => 2,
    });
    for family in ordered {
        if matches!(
            family,
            Family::OccurrenceSkips
                | Family::OccurrenceBlockMax
                | Family::OccurrenceGuards
                | Family::VectorOrigins
                | Family::VectorChanges
                | Family::VectorPopulations
                | Family::VectorPopulationWitnesses
                | Family::VectorSums
        ) {
            continue;
        }
        if !rows(connection, family, "public.docs").is_empty() {
            continue;
        }
        let layout = family.layout();
        let values = layout
            .columns
            .iter()
            .zip(layout.column_types)
            .zip(layout.nullable)
            .map(|((name, kind), nullable)| {
                if *name == "table_name" {
                    return SQLValue::Text("public.docs".into());
                }
                if *nullable {
                    return SQLValue::Null;
                }
                match kind {
                    NativeColumnType::Integer => SQLValue::Integer(1),
                    NativeColumnType::Real => SQLValue::Real(1.0),
                    NativeColumnType::Blob => SQLValue::Blob(vec![0, 1, 2, 255]),
                    NativeColumnType::Text | NativeColumnType::TextOrBlob => {
                        SQLValue::Text(if *name == "seed" { "1" } else { "n" }.into())
                    }
                }
            })
            .collect::<Vec<_>>();
        connection
            .with(|sqlite| {
                let columns = layout
                    .columns
                    .iter()
                    .map(|column| format!("\"{column}\""))
                    .collect::<Vec<_>>()
                    .join(",");
                let parameters = vec!["?"; values.len()].join(",");
                sqlite.execute(
                    &format!(
                        "INSERT INTO {} ({columns}) VALUES ({parameters})",
                        layout.table
                    ),
                    params_from_iter(values),
                )?;
                Ok(())
            })
            .unwrap_or_else(|error| panic!("seed {}: {error}", layout.table));
    }
}

fn canonical_records(
    transaction: uqa_storage::mvcc::StorageTransactionId,
    owner: NativeRecordOwner,
    control: &StorageReadControl,
) -> [NativeRecord; 2] {
    use rusqlite::types::ValueRef;
    use uqa_storage::diskann_index::format::{
        DiskANNCanonicalOrigin, DiskANNChangeIdentity, DiskANNVectorVersion,
    };
    let version = DiskANNVectorVersion::new(transaction, 1).unwrap();
    let origin = DiskANNCanonicalOrigin::new(version, 1, 1).unwrap().encode();
    let change = DiskANNChangeIdentity::new(1, version).encode();
    [
        (Family::VectorOrigins, ValueRef::Integer(1)),
        (Family::VectorChanges, ValueRef::Blob(&change)),
    ]
    .map(|(family, identity)| {
        NativeRecord::encode(
            family,
            owner,
            &[
                ValueRef::Text(b"public.docs"),
                ValueRef::Text(b"n"),
                identity,
                ValueRef::Blob(&origin),
            ],
            control,
        )
        .unwrap()
    })
}

fn population_records(
    transaction: uqa_storage::mvcc::StorageTransactionId,
    owner: NativeRecordOwner,
    control: &StorageReadControl,
) -> [NativeRecord; 2] {
    use rusqlite::types::ValueRef;
    use uqa_storage::diskann_index::{
        format::{DiskANNCanonicalOrigin, DiskANNGeneration, DiskANNVectorVersion},
        DiskANNCanonicalCounts, DiskANNPopulationState,
    };
    let generation = DiskANNGeneration::new([81; 16], 1, 2, 3).unwrap();
    let origin =
        DiskANNCanonicalOrigin::new(DiskANNVectorVersion::new(transaction, 1).unwrap(), 1, 1)
            .unwrap();
    let (state, witness) =
        DiskANNPopulationState::from_counts(generation, 1, DiskANNCanonicalCounts::default())
            .unwrap()
            .replaced(1, None, origin)
            .unwrap();
    let mut identity = [0; 40];
    identity[..16].copy_from_slice(&[81; 16]);
    identity[16..24].copy_from_slice(&1_u64.to_be_bytes());
    identity[24..32].copy_from_slice(&2_u64.to_be_bytes());
    identity[32..].copy_from_slice(&3_u64.to_be_bytes());
    [
        NativeRecord::encode(
            Family::VectorPopulations,
            owner,
            &[
                ValueRef::Text(b"public.docs"),
                ValueRef::Text(b"n"),
                ValueRef::Blob(&identity),
                ValueRef::Blob(&state.encode()),
            ],
            control,
        )
        .unwrap(),
        NativeRecord::encode(
            Family::VectorPopulationWitnesses,
            owner,
            &[
                ValueRef::Text(b"public.docs"),
                ValueRef::Text(b"n"),
                ValueRef::Blob(&identity),
                ValueRef::Integer(1),
                ValueRef::Blob(&witness.encode()),
            ],
            control,
        )
        .unwrap(),
    ]
}

pub(in crate::mvcc) fn seed_native_families(
    store: &SQLiteRecordStore,
    control: &StorageReadControl,
) {
    use rusqlite::types::ValueRef;
    use uqa_storage::mvcc::PreparedRecordCommit;
    let owner = NativeRecordOwner::Object {
        identity: [1; 16],
        generation: [1; 16],
    };
    let term = uqa_storage::TokenTermKey::from_text("alpha");
    let skips = NativeRecord::encode(
        Family::OccurrenceSkips,
        owner,
        &[
            ValueRef::Text(b"public.docs"),
            ValueRef::Text(b"n"),
            ValueRef::Blob(term.as_bytes()),
            ValueRef::Integer(1),
            ValueRef::Integer(0),
        ],
        control,
    )
    .unwrap();
    let bounds = NativeRecord::encode(
        Family::OccurrenceBlockMax,
        owner,
        &[
            ValueRef::Text(b"public.docs"),
            ValueRef::Text(b"n"),
            ValueRef::Blob(term.as_bytes()),
            ValueRef::Integer(0),
            ValueRef::Real(1.0),
            ValueRef::Text(b"fixture"),
        ],
        control,
    )
    .unwrap();
    let guard = NativeRecord::encode(
        Family::OccurrenceGuards,
        owner,
        &[ValueRef::Text(b"public.docs"), ValueRef::Integer(1)],
        control,
    )
    .unwrap();
    let ivf = ivf_guard(1, "n", control);
    let transaction = store.allocate_transaction(control).unwrap();
    let [origin, change] = canonical_records(transaction, owner, control);
    let [population, witness] = population_records(transaction, owner, control);
    let batch = PreparedRecordCommit::new(
        &[
            skips.write(None),
            bounds.write(None),
            guard.write(None),
            RecordWrite {
                value: None,
                ..ivf.write(None)
            },
            origin.write(None),
            change.write(None),
            population.write(None),
            witness.write(None),
        ],
        control,
    )
    .unwrap();
    store.commit(transaction, &batch, control).unwrap();
}

#[test]
fn table_rename_and_generation_transfer_preserve_every_native_owned_payload_and_history() {
    let connection = ManagedConnection::open_in_memory().unwrap();
    let catalog = Catalog::open(connection.clone()).unwrap();
    write(&connection, &catalog, "docs", 1, 1);
    write(&connection, &catalog, "untouched", 9, 9);
    seed_missing_families(&connection);
    let control = StorageReadControl::with_limit(1 << 24);
    let store = SQLiteRecordStore::for_native(&connection, &control).unwrap();
    seed_native_families(&store, &control);
    let original: Vec<_> = families()
        .map(|family| (family, rows(&connection, family, "public.docs")))
        .collect();
    assert!(original
        .iter()
        .any(|(family, rows)| *family == Family::VectorSums && !rows.is_empty()));
    let old = store.snapshot(&control).unwrap();
    bind(&connection);
    catalog
        .rename_table_data("public.docs", "public.renamed")
        .unwrap();
    let mut schema = catalog
        .load_tables()
        .unwrap()
        .into_iter()
        .find(|row| row.relation.name == "renamed")
        .unwrap();
    schema.storage_generation = [2; 16];
    catalog.save_table(&schema).unwrap();
    let latest = store.snapshot(&control).unwrap();
    assert_ivf_guard_history(&*old, &*latest, &control);
    for (family, before) in original {
        let column = family
            .layout()
            .columns
            .iter()
            .position(|column| *column == "table_name")
            .unwrap();
        let mut expected = before.clone();
        for row in &mut expected {
            row[column] = SQLValue::Text("public.renamed".into());
        }
        assert_eq!(
            rows(&connection, family, "public.renamed"),
            expected,
            "{}",
            family.layout().table
        );
        assert_eq!(rows(&connection, family, "public.docs").len(), 0);
        for (before, after) in before.iter().zip(&expected) {
            let record = NativeRecord::encode(
                family,
                NativeRecordOwner::Object {
                    identity: [1; 16],
                    generation: [1; 16],
                },
                &before.iter().map(Into::into).collect::<Vec<_>>(),
                &control,
            )
            .unwrap();
            assert_eq!(
                &***old
                    .get(record.key(), &control)
                    .unwrap()
                    .unwrap()
                    .value()
                    .unwrap(),
                record.row()
            );
            assert!(latest
                .get(record.key(), &control)
                .unwrap()
                .unwrap()
                .value()
                .is_none());
            let record = NativeRecord::encode(
                family,
                NativeRecordOwner::Object {
                    identity: [1; 16],
                    generation: [2; 16],
                },
                &after.iter().map(Into::into).collect::<Vec<_>>(),
                &control,
            )
            .unwrap();
            assert_eq!(
                &***latest
                    .get(record.key(), &control)
                    .unwrap()
                    .unwrap()
                    .value()
                    .unwrap(),
                record.row()
            );
        }
    }
    catalog.drop_table_and_data("public.renamed").unwrap();
    assert_ivf_guard_history(&*old, &*store.snapshot(&control).unwrap(), &control);
    for family in families() {
        assert_eq!(rows(&connection, family, "public.renamed").len(), 0);
    }
    assert_value(&connection, &catalog, "untouched", Some(9));
}
