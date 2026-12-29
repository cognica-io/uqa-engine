//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::sync::Arc;
use uqa_sql::ast::TableConstraintSet;
use uqa_sql::catalog::index::IndexRelationships;
use uqa_sql::catalog::table_definition::SharedTableDefinition;

fn fixture() -> (RelationIdentity, CatalogReadView) {
    let relation = RelationIdentity::new("public", "t");
    let uqa_sql::Statement::CreateTable(table) =
        uqa_sql::compile("CREATE TABLE t(v int CONSTRAINT one UNIQUE)")
            .unwrap()
            .remove(0)
    else {
        panic!("table declaration")
    };
    let mut columns = table.columns;
    let mut constraints = TableConstraintSet {
        key_constraints: table.key_constraints,
        ..Default::default()
    };
    let mut next = 1_u8;
    let mut allocate = |_: &str| {
        next += 1;
        Ok([next; 16])
    };
    uqa_sql::schema::constraint_metadata::materialize_constraint_metadata(
        &relation,
        &mut columns,
        &mut constraints,
        &mut allocate,
    )
    .unwrap();
    let mut snapshot = crate::catalog::test_support::empty_catalog()
        .snapshot()
        .clone();
    snapshot.tables.insert(
        relation.clone(),
        CatalogTableSnapshot {
            storage_options: constraints.storage_options.clone().into(),
            row_security: constraints.row_security.clone().into(),
            dropped_attributes: Vec::new().into(),
            row_type_array_name: None.into(),
            object_id: [1; 16],
            catalog_oids: uqa_sql::catalog::relation_oids::RelationCatalogOids::legacy(
                uqa_sql::catalog::relation_oids::RelationOidKind::Table,
                &[1; 16],
            ),
            security: Arc::new(crate::catalog::security::BoundTableSecurity::owner(
                uqa_sql::catalog::roles::RoleIdentity::BOOTSTRAP,
            ))
            .into(),
            columns: columns.clone().into(),
            columns_declared: true,
            checks: SharedTableDefinition::default(),
            foreign_keys: Vec::new().into(),
            keys: constraints.key_constraints.clone().into(),
            hierarchy: SharedTableDefinition::default(),
            persistence: uqa_sql::ast::RelationPersistence::Permanent,
        },
    );
    let change = super::super::constraints::prepare(
        &CatalogReadView::new(snapshot.clone()),
        "public.t",
        [1; 16],
        &columns,
        &constraints,
        &mut allocate,
    )
    .unwrap();
    snapshot.definitions.catalog_indexes = uqa_core::memory::RetainedValue::new(
        crate::catalog::test_support::index_rows(change.upserts),
    );
    (relation, CatalogReadView::new(snapshot))
}

#[test]
fn refresh_accepts_only_name_changes_on_the_same_unmodified_index() {
    let (root, before) = fixture();
    let rows = &before.snapshot().definitions.catalog_indexes;
    let old = RelationIdentity::new("public", "one");
    let new = RelationIdentity::new("public", "renamed");
    let mut refreshed = before.snapshot().clone();
    let current_rows =
        uqa_core::memory::RetainedValue::make_mut(&mut refreshed.definitions.catalog_indexes);
    let mut renamed = current_rows.get(&old).unwrap().clone();
    renamed.relation = new.clone();
    current_rows.rename(&old, renamed).unwrap();
    refreshed.tables.get_mut(&root).unwrap().keys.make_mut()[0].name = Some(new.name.clone());
    validate_snapshots(
        &before,
        &before,
        rows,
        &root,
        &CatalogReadView::new(refreshed.clone()),
    )
    .unwrap();
    for mutation in 0..3 {
        let mut changed = refreshed.clone();
        match mutation {
            0 => changed.tables.get_mut(&root).unwrap().object_id = [99; 16],
            1 => changed.tables.get_mut(&root).unwrap().keys.make_mut()[0]
                .columns
                .push("other".into()),
            _ => {
                let rows = uqa_core::memory::RetainedValue::make_mut(
                    &mut changed.definitions.catalog_indexes,
                );
                let mut row = rows.get(&new).unwrap().clone();
                let mut definition = super::super::index_definition(&row).unwrap();
                definition.catalog.as_mut().unwrap().identity.object_id = [99; 16];
                row.definition_json = Some(serde_json::to_string(&definition).unwrap());
                rows.replace(row).unwrap();
            }
        }
        let error = validate_snapshots(
            &before,
            &before,
            rows,
            &root,
            &CatalogReadView::new(changed),
        )
        .unwrap_err();
        assert_eq!(
            uqa_sql::catalog::errors::storage_error("test", &error).sqlstate(),
            Some("40001")
        );
    }
    let mut removal = rows.as_ref().clone();
    removal.remove(&old).unwrap();
    let error = validate_snapshots(
        &before,
        &before,
        &removal,
        &root,
        &CatalogReadView::new(refreshed),
    )
    .unwrap_err();
    assert_eq!(
        uqa_sql::catalog::errors::storage_error("test", &error).sqlstate(),
        Some("40001")
    );
}

#[test]
fn catalog_recheck_validates_metadata_without_planning_physical_builds() {
    let (root, before) = fixture();
    let rows = &before.snapshot().definitions.catalog_indexes;
    super::super::builds::PHYSICAL_BUILD_SELECTIONS.set(0);
    validate_snapshots(&before, &before, rows, &root, &before).unwrap();
    assert_eq!(
        super::super::builds::PHYSICAL_BUILD_SELECTIONS.get(),
        0,
        "a catalog recheck constructed an unused physical build plan"
    );

    let mut invalid = before.snapshot().clone();
    let invalid_rows =
        uqa_core::memory::RetainedValue::make_mut(&mut invalid.definitions.catalog_indexes);
    let mut row = invalid_rows.values().next().unwrap().clone();
    row.definition_json = Some("invalid JSON".into());
    invalid_rows.replace(row).unwrap();
    assert!(validate_snapshots(
        &before,
        &before,
        rows,
        &root,
        &CatalogReadView::new(invalid)
    )
    .is_err());
}

#[test]
fn catalog_recheck_partition_validation_visits_unrelated_tables_once() {
    for unrelated in [0, 60] {
        let (root, catalog) = fixture();
        let mut snapshot = catalog.snapshot().clone();
        let original = snapshot
            .definitions
            .catalog_indexes
            .values()
            .next()
            .unwrap()
            .clone();
        let uqa_sql::Statement::CreateTable(plain) =
            uqa_sql::compile("CREATE TABLE unrelated(v int)")
                .unwrap()
                .remove(0)
        else {
            panic!("table")
        };
        for index in 0..unrelated {
            let relation = RelationIdentity::new("public", format!("unrelated_{index}"));
            let mut table = snapshot.tables[&root].clone();
            table.object_id = [32 + index as u8; 16];
            table.catalog_oids = uqa_sql::catalog::relation_oids::RelationCatalogOids::legacy(
                uqa_sql::catalog::relation_oids::RelationOidKind::Table,
                &table.object_id,
            );
            table.columns = Arc::new(plain.columns.clone()).into();
            table.keys = Vec::new().into();
            let mut row = original.clone();
            row.relation = RelationIdentity::new("public", format!("unrelated_index_{index}"));
            row.table_name = relation.qualified_name();
            let mut definition = super::super::index_definition(&row).unwrap();
            let identity = definition.catalog.as_mut().unwrap();
            identity.identity.object_id = [96 + index as u8; 16];
            identity.identity.oid = 100_000 + index as i64;
            identity.table_object_id = table.object_id;
            identity.physical_key = format!("physical:{index}");
            definition.relationships = IndexRelationships::default();
            row.definition_json = Some(serde_json::to_string(&definition).unwrap());
            snapshot.tables.insert(relation, table);
            uqa_core::memory::RetainedValue::make_mut(&mut snapshot.definitions.catalog_indexes)
                .insert(row, uqa_sql::ast::RelationPersistence::Permanent)
                .unwrap();
        }
        let catalog = CatalogReadView::new(snapshot);
        super::super::validation::PARTITION_TABLE_VISITS.set(0);
        validate_snapshots(
            &catalog,
            &catalog,
            &catalog.snapshot().definitions.catalog_indexes,
            &root,
            &catalog,
        )
        .unwrap();
        assert_eq!(
            super::super::validation::PARTITION_TABLE_VISITS.get(),
            catalog.snapshot().tables.len(),
            "partition validation rescanned every table for every unrelated index"
        );

        let mut unindexed = catalog.snapshot().clone();
        unindexed.definitions.catalog_indexes = uqa_core::memory::RetainedValue::default();
        for table in unindexed.tables.values_mut() {
            table.columns = Arc::new(plain.columns.clone()).into();
            table.keys = Vec::new().into();
        }
        let unindexed = CatalogReadView::new(unindexed);
        super::super::validation::PARTITION_TABLE_VISITS.set(0);
        validate_snapshots(
            &unindexed,
            &unindexed,
            &unindexed.snapshot().definitions.catalog_indexes,
            &root,
            &unindexed,
        )
        .unwrap();
        assert_eq!(super::super::validation::PARTITION_TABLE_VISITS.get(), 0);
    }
}

#[test]
fn catalog_recheck_keeps_missing_partition_index_errors() {
    let (root, catalog) = fixture();
    let uqa_sql::Statement::CreateTable(parent) =
        uqa_sql::compile("CREATE TABLE t(v int UNIQUE) PARTITION BY LIST(v)")
            .unwrap()
            .remove(0)
    else {
        panic!("partitioned table")
    };
    let mut snapshot = catalog.snapshot().clone();
    snapshot.tables.get_mut(&root).unwrap().hierarchy = Arc::new(parent.hierarchy).into();
    let child = RelationIdentity::new("public", "child");
    let child_table = crate::catalog::test_support::table_snapshot(
        [20; 16],
        parent.columns,
        TableConstraintSet {
            hierarchy: uqa_sql::ast::TableHierarchy {
                parents: vec![root.qualified_name()],
                partition_bound: Some(uqa_sql::ast::PartitionBound::List(vec![
                    uqa_sql::ast::Expr::Literal(uqa_core::Value::Int(1)),
                ])),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    snapshot.tables.insert(child, child_table);
    let catalog = CatalogReadView::new(snapshot);
    let error = validate_snapshots(
        &catalog,
        &catalog,
        &catalog.snapshot().definitions.catalog_indexes,
        &root,
        &catalog,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("partition has no attached child index"),
        "{error}"
    );
}
