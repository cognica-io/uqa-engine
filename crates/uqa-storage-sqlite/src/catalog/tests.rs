//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

mod cache_revisions;
mod foreign_provenance;
mod foreign_servers;
mod graph_path_owners;
mod metadata;
mod metadata_prefix;
mod migration;
mod table_input;
mod text_input;
mod version_migrations;
mod view_provenance;

fn fresh() -> Catalog {
    let mc = ManagedConnection::open_in_memory().unwrap();
    Catalog::open(mc).unwrap()
}

fn empty_table(schema: &str, name: &str) -> TableSchema {
    TableSchema {
        relation: RelationIdentity::new(schema, name),
        security: uqa_storage::RelationSecurityRow::legacy("uqa"),
        object_id: [1; 16],
        storage_generation: [1; 16],
        analyzer_json: "{}".into(),
        fts_fields: Vec::new(),
        vector_fields: Vec::new(),
        columns_json: "[]".into(),
        constraints_json: String::new(),
    }
}

fn sample_sequence_acl() -> Vec<uqa_storage::catalog::SequenceAclEntry> {
    vec![uqa_storage::catalog::SequenceAclEntry {
        role: "sequence_reader".into(),
        grantor: Some("sequence_owner".into()),
        privileges: uqa_storage::catalog::SequencePrivileges {
            select: true,
            update: false,
            usage: true,
        },
        grant_options: uqa_storage::catalog::SequencePrivileges {
            usage: true,
            ..uqa_storage::catalog::SequencePrivileges::default()
        },
    }]
}

fn legacy_security(
    row: &uqa_storage::RelationSecurityRow,
) -> &uqa_core::catalog_acl::LegacyRelationSecurity {
    let uqa_storage::RelationSecurityRow::Legacy(security) = row else {
        panic!("legacy fixture unexpectedly acquired role identities");
    };
    security
}

fn sample_table_acl() -> Vec<uqa_storage::catalog::TableAclEntry> {
    vec![uqa_storage::catalog::TableAclEntry {
        role: "article_reader".into(),
        grantor: Some("article_owner".into()),
        privileges: uqa_storage::catalog::TablePrivileges {
            select: true,
            maintain: true,
            ..uqa_storage::catalog::TablePrivileges::default()
        },
        grant_options: uqa_storage::catalog::TablePrivileges {
            select: true,
            ..uqa_storage::catalog::TablePrivileges::default()
        },
    }]
}

#[test]
fn view_rows_round_trip_role_ownership() {
    let catalog = fresh();
    catalog.save_schema("application").unwrap();
    let acl = sample_table_acl();
    let column_acls =
        uqa_core::memory::OwnedMap::from_iter([("title".to_string(), sample_table_acl())]);
    catalog
        .save_view(&ViewRow {
            relation: RelationIdentity::new("application", "owned_view"),
            security: uqa_storage::RelationSecurityRow::Legacy(
                uqa_core::catalog_acl::LegacyRelationSecurity {
                    role_owner: "view_owner".into(),
                    acl: Some(acl.clone()),
                    column_acls: column_acls.clone(),
                },
            ),
            definition_json: r#"{"query":"definition"}"#.into(),
        })
        .unwrap();

    let view = catalog.load_views().unwrap().remove(0);
    assert_eq!(
        view.relation,
        RelationIdentity::new("application", "owned_view")
    );
    assert_eq!(legacy_security(&view.security).role_owner, "view_owner");
    assert_eq!(legacy_security(&view.security).acl, Some(acl));
    assert_eq!(legacy_security(&view.security).column_acls, column_acls);
    assert_eq!(view.definition_json, r#"{"query":"definition"}"#);
}

#[test]
fn view_and_foreign_table_renames_move_rows_and_relation_claims_atomically() {
    let catalog = fresh();
    catalog.save_schema("application").unwrap();
    let view = RelationIdentity::new("application", "source_view");
    let renamed_view = RelationIdentity::new("application", "renamed_view");
    let foreign = RelationIdentity::new("application", "source_foreign");
    let renamed_foreign = RelationIdentity::new("application", "renamed_foreign");
    catalog
        .save_view(&ViewRow {
            relation: view.clone(),
            security: uqa_storage::RelationSecurityRow::legacy("uqa"),
            definition_json: "view-definition".into(),
        })
        .unwrap();
    catalog
        .save_foreign_table(&ForeignTableRow {
            relation: foreign.clone(),
            security: uqa_storage::RelationSecurityRow::legacy("uqa"),
            server_name: "memory".into(),
            columns_json: "[]".into(),
            options_json: "{}".into(),
        })
        .unwrap();

    assert!(catalog.rename_view(&view, &renamed_view).unwrap());
    assert!(catalog
        .rename_foreign_table(&foreign, &renamed_foreign)
        .unwrap());
    assert!(!catalog
        .rename_view(&RelationIdentity::new("application", "missing"), &view)
        .unwrap());
    assert!(catalog
        .rename_view(&renamed_view, &renamed_foreign)
        .is_err());
    assert_eq!(catalog.load_views().unwrap()[0].relation, renamed_view);
    assert_eq!(
        catalog.load_foreign_tables().unwrap()[0].relation,
        renamed_foreign
    );

    catalog
        .save_view(&ViewRow {
            relation: view,
            security: uqa_storage::RelationSecurityRow::legacy("uqa"),
            definition_json: "replacement-view-definition".into(),
        })
        .unwrap();
    catalog
        .save_foreign_table(&ForeignTableRow {
            relation: foreign,
            security: uqa_storage::RelationSecurityRow::legacy("uqa"),
            server_name: "memory".into(),
            columns_json: "[]".into(),
            options_json: "{}".into(),
        })
        .unwrap();
    assert_eq!(catalog.load_views().unwrap().len(), 2);
    assert_eq!(catalog.load_foreign_tables().unwrap().len(), 2);
}

#[test]
fn migration_creates_tables_table() {
    let cat = fresh();
    cat.conn
        .with(|c| {
            let count: u32 = c.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = '_tables'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(count, 1);
            Ok(())
        })
        .unwrap();
}

#[test]
fn save_load_round_trip() {
    let cat = fresh();
    let acl = sample_table_acl();
    let column_acls =
        uqa_core::memory::OwnedMap::from_iter([("title".to_string(), sample_table_acl())]);
    let schema = TableSchema {
        relation: RelationIdentity::new("public", "articles"),
        security: uqa_storage::RelationSecurityRow::Legacy(
            uqa_core::catalog_acl::LegacyRelationSecurity {
                role_owner: "article_owner".into(),
                acl: Some(acl.clone()),
                column_acls: column_acls.clone(),
            },
        ),
        object_id: [1; 16],
        storage_generation: [1; 16],
        analyzer_json:
            "{\"tokenizer\":{\"type\":\"standard\"},\"token_filters\":[],\"char_filters\":[]}"
                .into(),
        fts_fields: vec!["title".into(), "body".into()],
        vector_fields: vec![VectorFieldSchema {
            field: "embedding".into(),
            dimensions: 768,
        }],
        columns_json: String::new(),
        constraints_json: r#"{"checks":[],"foreign_keys":[],"key_constraints":[]}"#.into(),
    };
    cat.save_table(&schema).unwrap();
    let loaded = cat.load_tables().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].relation.qualified_name(), "public.articles");
    assert_eq!(
        legacy_security(&loaded[0].security).role_owner,
        "article_owner"
    );
    assert_eq!(legacy_security(&loaded[0].security).acl, Some(acl));
    assert_eq!(
        legacy_security(&loaded[0].security).column_acls,
        column_acls
    );
    assert_eq!(loaded[0].object_id, [1; 16]);
    assert_eq!(loaded[0].storage_generation, [1; 16]);
    assert_eq!(loaded[0].fts_fields, vec!["title", "body"]);
    assert_eq!(loaded[0].vector_fields.len(), 1);
    assert_eq!(loaded[0].vector_fields[0].field, "embedding");
    assert_eq!(loaded[0].vector_fields[0].dimensions, 768);
    assert_eq!(loaded[0].columns_json, "");
    assert_eq!(loaded[0].constraints_json, schema.constraints_json);
}

#[test]
fn catalog_facade_trait_object_round_trips_table() {
    let cat = fresh();
    let facade: &dyn CatalogFacade = &cat;
    let schema = TableSchema {
        relation: RelationIdentity::new("public", "facade_articles"),
        security: uqa_storage::RelationSecurityRow::legacy("facade_owner"),
        object_id: [2; 16],
        storage_generation: [2; 16],
        analyzer_json:
            "{\"tokenizer\":{\"type\":\"standard\"},\"token_filters\":[],\"char_filters\":[]}"
                .into(),
        fts_fields: vec!["title".into()],
        vector_fields: vec![VectorFieldSchema {
            field: "embedding".into(),
            dimensions: 128,
        }],
        columns_json: String::new(),
        constraints_json: String::new(),
    };
    facade.save_table(&schema).unwrap();
    let loaded = facade.load_tables().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(
        loaded[0].relation.qualified_name(),
        "public.facade_articles"
    );
    assert_eq!(
        legacy_security(&loaded[0].security).role_owner,
        "facade_owner"
    );
}

#[test]
fn sequence_set_value_preserves_the_next_allocation_state() {
    let connection = ManagedConnection::open_in_memory().unwrap();
    let catalog = Catalog::open(connection).unwrap();
    let object_id = [7; 16];
    let owner = uqa_storage::catalog::SequenceOwner {
        table_object_id: [5; 16],
        column_object_id: [6; 16],
        dependency: uqa_storage::catalog::SequenceOwnerDependency::Internal,
    };
    let acl = sample_sequence_acl();
    catalog
        .create_sequence_row(&SequenceRow {
            relation: RelationIdentity::new("public", "controlled"),
            security: uqa_storage::SequenceSecurityRow::Legacy(
                uqa_core::catalog_sequence::LegacySequenceSecurity {
                    role_owner: "sequence_owner".into(),
                    acl: Some(acl.clone()),
                },
            ),
            object_id,
            definition_generation: object_id,
            start: 1,
            increment: 2,
            current: 1,
            called: false,
            log_count: 0,
            persistence: "p".into(),
            options: SequenceOptions::default(),
            owner: Some(owner),
        })
        .unwrap();

    assert_eq!(
        catalog
            .next_sequence_value("public.controlled", [8; 16])
            .unwrap(),
        None
    );
    assert_eq!(
        catalog
            .set_sequence_value("public.controlled", object_id, object_id, 7, false, 0)
            .unwrap(),
        uqa_storage::SequenceSetValueResult::Set(7)
    );
    let unchanged = catalog.load_sequence_rows().unwrap();
    assert_eq!(
        catalog
            .set_sequence_value("public.controlled", object_id, [8; 16], 75, true, 0)
            .unwrap(),
        uqa_storage::SequenceSetValueResult::DefinitionChanged
    );
    assert!(catalog
        .set_sequence_value("public.controlled", object_id, object_id, 75, true, -1)
        .is_err());
    assert_eq!(catalog.load_sequence_rows().unwrap(), unchanged);
    let uncalled = catalog.load_sequence_rows().unwrap().remove(0);
    assert_eq!(uncalled.current, 7);
    assert!(!uncalled.called);
    assert_eq!(uncalled.owner, Some(owner));
    assert_eq!(
        uncalled.security,
        uqa_storage::SequenceSecurityRow::Legacy(
            uqa_core::catalog_sequence::LegacySequenceSecurity {
                role_owner: "sequence_owner".into(),
                acl: Some(acl)
            }
        )
    );
    assert_eq!(
        catalog
            .next_sequence_value("public.controlled", object_id)
            .unwrap(),
        Some(7)
    );
    assert_eq!(
        catalog
            .next_sequence_value("public.controlled", object_id)
            .unwrap(),
        Some(9)
    );
    assert_eq!(
        catalog
            .set_sequence_value("public.controlled", object_id, object_id, 20, true, 0)
            .unwrap(),
        uqa_storage::SequenceSetValueResult::Set(20)
    );
    assert_eq!(
        catalog
            .next_sequence_value("public.controlled", object_id)
            .unwrap(),
        Some(22)
    );
}

#[test]
fn sequence_reservations_cycle_at_the_configured_bounds() {
    let catalog = fresh();
    let cycling_id = [9; 16];
    catalog
        .create_sequence_row(&SequenceRow {
            relation: RelationIdentity::new("public", "cycling"),
            security: uqa_storage::SequenceSecurityRow::bootstrap(),
            object_id: cycling_id,
            definition_generation: cycling_id,
            start: 5,
            increment: 3,
            current: 5,
            called: false,
            log_count: 0,
            persistence: "p".into(),
            options: uqa_storage::catalog::SequenceOptions {
                data_type: "integer".into(),
                min_value: Some(2),
                max_value: Some(5),
                cycle: true,
                cache_size: 1,
            },
            owner: None,
        })
        .unwrap();
    for expected in [5, 2, 5, 2] {
        assert_eq!(
            catalog
                .next_sequence_value("public.cycling", cycling_id)
                .unwrap(),
            Some(expected)
        );
    }
}

#[test]
fn sqlite_sequence_rename_moves_catalog_identity_and_value_atomically() {
    let catalog = fresh();
    let object_id = [17; 16];
    catalog.save_schema("archive").unwrap();
    catalog
        .create_sequence_row(&SequenceRow {
            relation: RelationIdentity::new("public", "ids"),
            security: uqa_storage::SequenceSecurityRow::bootstrap(),
            object_id,
            definition_generation: [18; 16],
            start: 1,
            increment: 1,
            current: 7,
            called: true,
            log_count: 0,
            persistence: "u".into(),
            options: SequenceOptions {
                cache_size: 3,
                ..SequenceOptions::default()
            },
            owner: None,
        })
        .unwrap();

    assert!(catalog
        .rename_sequence_row("public.ids", "archive.renamed_ids")
        .unwrap());
    assert_eq!(
        catalog
            .next_sequence_value("public.ids", object_id)
            .unwrap(),
        None
    );
    assert_eq!(
        catalog
            .next_sequence_value("archive.renamed_ids", object_id)
            .unwrap(),
        Some(8)
    );
    let row = catalog.load_sequence_rows().unwrap().remove(0);
    assert_eq!(
        row.relation,
        RelationIdentity::new("archive", "renamed_ids")
    );
    assert_eq!(row.object_id, object_id);
    assert_eq!(row.definition_generation, [18; 16]);
    assert_eq!(row.persistence, "u");

    catalog
        .create_sequence_row(&SequenceRow {
            relation: RelationIdentity::new("public", "occupied"),
            security: uqa_storage::SequenceSecurityRow::bootstrap(),
            object_id: [19; 16],
            definition_generation: [19; 16],
            start: 1,
            increment: 1,
            current: 1,
            called: false,
            log_count: 0,
            persistence: "p".into(),
            options: SequenceOptions::default(),
            owner: None,
        })
        .unwrap();
    assert!(catalog
        .rename_sequence_row("archive.renamed_ids", "public.occupied")
        .unwrap_err()
        .to_string()
        .contains("already exists"));
    assert_eq!(catalog.load_sequence_rows().unwrap().len(), 2);
}

#[test]
fn sqlite_sequence_reservations_are_atomic_and_stop_at_the_configured_bound() {
    let connection = ManagedConnection::open_in_memory().unwrap();
    let catalog = Catalog::open(connection).unwrap();
    let object_id = [11; 16];
    let generation = [12; 16];
    catalog
        .create_sequence_row(&SequenceRow {
            relation: RelationIdentity::new("public", "cached"),
            security: uqa_storage::SequenceSecurityRow::bootstrap(),
            object_id,
            definition_generation: generation,
            start: 1,
            increment: 1,
            current: 1,
            called: false,
            log_count: 0,
            persistence: "p".into(),
            options: SequenceOptions {
                min_value: Some(1),
                max_value: Some(3),
                cache_size: 5,
                ..SequenceOptions::default()
            },
            owner: None,
        })
        .unwrap();

    assert_eq!(
        catalog
            .reserve_sequence_values("public.cached", object_id, generation)
            .unwrap(),
        SequenceReservationResult::Reserved(uqa_storage::catalog::SequenceValueReservation {
            first_value: 1,
            last_value: 3,
            count: 3,
            log_count: 0,
        })
    );
    assert_eq!(
        catalog
            .reserve_sequence_values("public.cached", object_id, generation)
            .unwrap(),
        SequenceReservationResult::Exhausted
    );
    let mut row = catalog.load_sequence_rows().unwrap().remove(0);
    row.options.cycle = true;
    row.definition_generation = [13; 16];
    assert!(catalog.replace_sequence_row(&row).unwrap());
    assert_eq!(
        catalog
            .reserve_sequence_values("public.cached", object_id, generation)
            .unwrap(),
        SequenceReservationResult::DefinitionChanged
    );
    assert_eq!(
        catalog
            .reserve_sequence_values("public.cached", object_id, [13; 16])
            .unwrap(),
        SequenceReservationResult::Reserved(uqa_storage::catalog::SequenceValueReservation {
            first_value: 1,
            last_value: 3,
            count: 3,
            log_count: 0,
        })
    );
}

#[test]
fn corrupt_catalog_index_columns_abort_column_lifecycle() {
    let cat = fresh();
    cat.save_table(&empty_table("public", "docs")).unwrap();
    cat.save_catalog_index(
        &RelationIdentity::new("public", "broken"),
        "btree",
        "public.docs",
        "not-json",
        "{}",
    )
    .unwrap();

    assert!(matches!(
        cat.drop_column_data("public.docs", "title"),
        Err(SQLiteError::Serde(_))
    ));
    assert_eq!(cat.load_catalog_indexes().unwrap().len(), 1);
    assert!(matches!(
        cat.rename_column_data("public.docs", "title", "headline"),
        Err(SQLiteError::Serde(_))
    ));
    assert_eq!(
        cat.load_catalog_indexes().unwrap()[0].columns_json,
        "not-json"
    );
}

#[test]
fn catalog_index_storage_enforces_schema_parent_and_shared_namespace_identity() {
    let cat = fresh();
    cat.save_schema("app").unwrap();
    cat.save_schema("archive").unwrap();
    cat.save_table(&empty_table("app", "docs")).unwrap();
    let index = RelationIdentity::new("app", "docs_idx");
    cat.save_catalog_index(&index, "btree", "app.docs", "[\"id\"]", "{}")
        .unwrap();
    cat.save_catalog_index(&index, "gin", "app.docs", "[\"id\"]", "{}")
        .unwrap();
    assert_eq!(cat.load_catalog_indexes().unwrap().len(), 1);
    CatalogFacade::migrate_relation_namespace(&cat).unwrap();
    let parent_kind = cat
        .conn
        .with(|connection| {
            Ok(connection.query_row(
                "SELECT kind FROM _relations
                  WHERE schema_name = 'app' AND relation_name = 'docs_idx'",
                [],
                |row| row.get::<_, String>(0),
            )?)
        })
        .unwrap();
    assert_eq!(parent_kind, "index");
    assert!(cat
        .save_catalog_index(
            &RelationIdentity::new("archive", "docs_idx"),
            "btree",
            "app.docs",
            "[\"id\"]",
            "{}",
        )
        .is_err());
    assert!(cat
        .save_catalog_index(
            &RelationIdentity::new("app", "missing_idx"),
            "btree",
            "app.missing",
            "[\"id\"]",
            "{}",
        )
        .is_err());
    assert!(cat.save_table(&empty_table("app", "docs_idx")).is_err());
    assert!(cat
        .save_catalog_index(
            &RelationIdentity::new("app", "docs"),
            "btree",
            "app.docs",
            "[\"id\"]",
            "{}",
        )
        .is_err());

    cat.drop_catalog_index(&index).unwrap();
    CatalogFacade::migrate_relation_namespace(&cat).unwrap();
    assert!(cat.load_catalog_indexes().unwrap().is_empty());
    let remaining_parent = cat
        .conn
        .with(|connection| {
            Ok(connection.query_row(
                "SELECT COUNT(*) FROM _relations
                  WHERE schema_name = 'app' AND relation_name = 'docs_idx'",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert_eq!(remaining_parent, 0);
}

#[test]
fn negative_sqlite_graph_keys_retain_all_identity_bits_on_read() {
    let cat = fresh();
    cat.conn
        .with(|connection| {
            connection.execute(
                "INSERT INTO _graph_vertices (vertex_id, label, properties_json)
                 VALUES (-1, 'person', '{}')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(cat.load_vertices().unwrap()[0].0, u64::MAX);

    cat.conn
        .with(|connection| {
            connection.execute("DELETE FROM _graph_vertices", [])?;
            connection.execute(
                "INSERT INTO _graph_edges
                    (edge_id, source_id, target_id, label, properties_json)
                 VALUES (1, -2, 3, 'knows', '{}')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(cat.load_edges().unwrap()[0].source_id, u64::MAX - 1);

    cat.conn
        .with(|connection| {
            connection.execute(
                "INSERT INTO _graph_membership (entity_type, entity_id, graph_name)
                 VALUES ('vertex', -3, 'g')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(cat.load_graph_memberships().unwrap()[0].1, u64::MAX - 2);
}

#[test]
fn graph_identity_pages_and_maximum_use_unsigned_order() {
    let cat = fresh();
    let ids = [
        0,
        i64::MAX.cast_unsigned(),
        i64::MIN.cast_unsigned(),
        u64::MAX,
    ];
    let filter = uqa_storage::GraphEntityFilter::new(uqa_storage::GraphEntityKind::Vertex, None);
    for id in ids {
        cat.save_vertex(id, "person", "{}").unwrap();
    }
    assert_eq!(
        cat.graph_entity_max_id(filter.kind).unwrap(),
        Some(u64::MAX)
    );
    for (at, expected) in ids.iter().enumerate() {
        let after = at.checked_sub(1).map(|i| ids[i]);
        assert_eq!(cat.graph_entity_ids(filter, after, 1).unwrap(), [*expected]);
        assert_eq!(cat.graph_entity_ids(filter, after, 4).unwrap(), ids[at..]);
    }
    assert!(cat
        .graph_entity_ids(filter, Some(u64::MAX), 4)
        .unwrap()
        .is_empty());
}

#[test]
fn hydrated_graphs_keep_unsigned_order_for_each_kind_and_graph() {
    let ids = [
        1,
        i64::MAX.cast_unsigned(),
        i64::MIN.cast_unsigned(),
        u64::MAX,
    ];
    for native in [false, true] {
        let cat = fresh();
        if native {
            cat.conn
                .bind_native_records(uqa_storage::mvcc::VersionedSessionOptions::default())
                .unwrap();
        }
        for &id in ids.iter().rev() {
            cat.save_vertex(id, "person", "{}").unwrap();
            cat.save_edge(id, ids[0], id, "knows", "{}").unwrap();
        }
        for name in ["a", "b"] {
            cat.save_named_graph(name).unwrap();
            for &id in &ids {
                for kind in ["vertex", "edge"] {
                    cat.save_graph_membership(kind, id, name).unwrap();
                }
            }
            let snapshot = cat.load_named_graph_snapshot(name).unwrap().unwrap();
            assert_eq!(
                snapshot
                    .vertices
                    .iter()
                    .map(|row| row.vertex_id)
                    .collect::<Vec<_>>(),
                ids
            );
            assert_eq!(
                snapshot
                    .edges
                    .iter()
                    .map(|row| row.edge_id)
                    .collect::<Vec<_>>(),
                ids
            );
        }
        assert_eq!(
            cat.load_vertices()
                .unwrap()
                .iter()
                .map(|row| row.0)
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(
            cat.load_edges()
                .unwrap()
                .iter()
                .map(|row| row.edge_id)
                .collect::<Vec<_>>(),
            ids
        );
        let members = cat.load_graph_memberships().unwrap();
        let expected: Vec<_> = ["a", "b"]
            .into_iter()
            .flat_map(|name| {
                ["edge", "vertex"].into_iter().flat_map(move |kind| {
                    ids.into_iter()
                        .map(move |id| (kind.to_owned(), id, name.to_owned()))
                })
            })
            .collect();
        assert_eq!(members, expected);
    }
}
