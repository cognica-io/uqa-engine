//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::roles::{RoleDefinitions, RoleMemberships};
use std::collections::BTreeSet;

#[test]
fn predicate_locking_distinguishes_pinned_metadata_from_extension_tables() {
    // PostgreSQL 18 PredicateLockingNeededForRelation exempts pinned relations; extension tables remain ordinary data.
    for name in [
        "pg_catalog.pg_namespace",
        "pg_catalog.pg_class",
        "pg_catalog.pg_attribute",
        "pg_catalog.pg_authid",
        "information_schema.schemata",
        "information_schema.tables",
    ] {
        let relation = SystemRelation::from_qualified_name(name).unwrap();
        assert!(!relation.tracks_serializable_reads(), "{name}");
        for source in relation.view_sources() {
            assert!(!source.tracks_serializable_reads(), "{name}: {source:?}");
        }
    }
    for name in ["ag_catalog.ag_graph", "ag_catalog.ag_label"] {
        assert!(SystemRelation::from_qualified_name(name)
            .unwrap()
            .tracks_serializable_reads());
    }
    for name in ["public.pg_namespace", "public.ag_graph", "pg_namespace"] {
        assert_eq!(SystemRelation::from_qualified_name(name), None);
    }
}

#[test]
fn cursor_catalog_has_postgresql_identity_and_typed_declaration_columns() {
    use crate::ColumnType;
    let relation = VirtualRelation::PgCursors;
    assert_eq!(relation.oid(), 12077);
    assert_eq!(relation.kind(), "view");
    assert_eq!(
        relation.schema(),
        vec![
            ("name".into(), ColumnType::Text),
            ("statement".into(), ColumnType::Text),
            ("is_holdable".into(), ColumnType::Boolean),
            ("is_binary".into(), ColumnType::Boolean),
            ("is_scrollable".into(), ColumnType::Boolean),
            ("creation_time".into(), ColumnType::TimestampTz),
        ]
    );
}

#[test]
fn language_catalog_preserves_identity_and_postgresql_attribute_types() {
    use crate::catalog::type_metadata::pg_type_oid;

    let relation = VirtualRelation::PgLanguage;
    assert_eq!(relation.oid(), 2612);
    assert_eq!(relation.kind(), "table");
    assert!(relation.accepts_row_lock());
    assert_eq!(
        SystemRelation::from_qualified_name("pg_catalog.pg_language"),
        Some(SystemRelation::Projected(relation))
    );
    let columns = relation.schema();
    assert_eq!(
        columns
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        [
            "oid",
            "lanname",
            "lanowner",
            "lanispl",
            "lanpltrusted",
            "lanplcallfoid",
            "laninline",
            "lanvalidator",
            "lanacl"
        ]
    );
    assert_eq!(
        columns
            .iter()
            .map(|(_, ty)| pg_type_oid(ty))
            .collect::<Vec<_>>(),
        [26, 19, 26, 16, 16, 26, 26, 26, 1034]
    );
    assert!(!SystemRelation::Projected(relation).tracks_serializable_reads());
}

#[test]
fn extension_catalog_preserves_identity_and_postgresql_attribute_types() {
    use crate::catalog::type_metadata::pg_type_oid;
    let relation = VirtualRelation::PgExtension;
    assert_eq!(relation.oid(), 3079);
    assert_eq!(relation.kind(), "table");
    assert!(relation.accepts_row_lock());
    assert_eq!(
        SystemRelation::from_qualified_name("pg_catalog.pg_extension"),
        Some(SystemRelation::Projected(relation))
    );
    assert_eq!(
        relation
            .schema()
            .iter()
            .map(|(_, ty)| pg_type_oid(ty))
            .collect::<Vec<_>>(),
        [26, 19, 26, 26, 16, 25, 1028, 1009]
    );
    assert!(!SystemRelation::Projected(relation).tracks_serializable_reads());
}

// PostgreSQL 18.4 rewrite range tables, traversed in LockViewRecurse order.
#[test]
fn system_view_sources_preserve_postgresql_reference_order() {
    for (name, expected) in [
        ("pg_catalog.pg_roles", "pg_catalog.pg_authid,pg_catalog.pg_db_role_setting"),
        ("pg_catalog.pg_shadow", "pg_catalog.pg_authid,pg_catalog.pg_db_role_setting"),
        ("pg_catalog.pg_user", "pg_catalog.pg_shadow"),
        ("pg_catalog.pg_group", "pg_catalog.pg_authid,pg_catalog.pg_auth_members"),
        ("pg_catalog.pg_available_extensions", "pg_catalog.pg_extension"),
        ("pg_catalog.pg_available_extension_versions", "pg_catalog.pg_extension"),
        ("pg_catalog.pg_stats", "pg_catalog.pg_statistic,pg_catalog.pg_class,pg_catalog.pg_attribute,pg_catalog.pg_namespace"),
        ("pg_catalog.pg_rules", "pg_catalog.pg_rewrite,pg_catalog.pg_class,pg_catalog.pg_namespace"),
        ("pg_catalog.pg_views", "pg_catalog.pg_class,pg_catalog.pg_namespace"),
        ("pg_catalog.pg_tables", "pg_catalog.pg_class,pg_catalog.pg_namespace,pg_catalog.pg_tablespace"),
        ("pg_catalog.pg_matviews", "pg_catalog.pg_class,pg_catalog.pg_namespace,pg_catalog.pg_tablespace"),
        ("pg_catalog.pg_indexes", "pg_catalog.pg_index,pg_catalog.pg_class,pg_catalog.pg_class,pg_catalog.pg_namespace,pg_catalog.pg_tablespace"),
        ("pg_catalog.pg_seclabels", "pg_catalog.pg_seclabel,pg_catalog.pg_class,pg_catalog.pg_namespace,pg_catalog.pg_seclabel,pg_catalog.pg_class,pg_catalog.pg_attribute,pg_catalog.pg_namespace,pg_catalog.pg_seclabel,pg_catalog.pg_proc,pg_catalog.pg_namespace,pg_catalog.pg_seclabel,pg_catalog.pg_type,pg_catalog.pg_namespace,pg_catalog.pg_seclabel,pg_catalog.pg_largeobject_metadata,pg_catalog.pg_seclabel,pg_catalog.pg_language,pg_catalog.pg_seclabel,pg_catalog.pg_namespace,pg_catalog.pg_seclabel,pg_catalog.pg_event_trigger,pg_catalog.pg_seclabel,pg_catalog.pg_publication,pg_catalog.pg_shseclabel,pg_catalog.pg_subscription,pg_catalog.pg_shseclabel,pg_catalog.pg_database,pg_catalog.pg_shseclabel,pg_catalog.pg_tablespace,pg_catalog.pg_shseclabel,pg_catalog.pg_authid"),
        ("pg_catalog.pg_sequences", "pg_catalog.pg_sequence,pg_catalog.pg_class,pg_catalog.pg_namespace"),
        ("pg_catalog.pg_prepared_statements", ""),
        ("pg_catalog.pg_cursors", ""),
        ("pg_catalog.pg_settings", ""),
        ("information_schema.information_schema_catalog_name", ""),
        ("information_schema.column_privileges", "pg_catalog.pg_namespace,pg_catalog.pg_authid,pg_catalog.pg_attribute,pg_catalog.pg_class,pg_catalog.pg_class,pg_catalog.pg_attribute,pg_catalog.pg_class,pg_catalog.pg_authid"),
        ("information_schema.columns", "pg_catalog.pg_attribute,pg_catalog.pg_attrdef,pg_catalog.pg_class,pg_catalog.pg_namespace,pg_catalog.pg_type,pg_catalog.pg_namespace,pg_catalog.pg_type,pg_catalog.pg_namespace,pg_catalog.pg_collation,pg_catalog.pg_namespace,pg_catalog.pg_depend,pg_catalog.pg_sequence"),
        ("information_schema.enabled_roles", "pg_catalog.pg_authid"),
        ("information_schema.key_column_usage", "pg_catalog.pg_attribute,pg_catalog.pg_namespace,pg_catalog.pg_class,pg_catalog.pg_namespace,pg_catalog.pg_constraint"),
        ("information_schema.role_column_grants", "information_schema.column_privileges,information_schema.enabled_roles,information_schema.enabled_roles"),
        ("information_schema.routines", "pg_catalog.pg_namespace,pg_catalog.pg_proc,pg_catalog.pg_language,pg_catalog.pg_type,pg_catalog.pg_namespace"),
        ("information_schema.schemata", "pg_catalog.pg_namespace,pg_catalog.pg_authid"),
        ("information_schema.sequences", "pg_catalog.pg_namespace,pg_catalog.pg_class,pg_catalog.pg_sequence,pg_catalog.pg_depend"),
        ("information_schema.table_constraints", "pg_catalog.pg_namespace,pg_catalog.pg_namespace,pg_catalog.pg_constraint,pg_catalog.pg_class,pg_catalog.pg_index"),
        ("information_schema.tables", "pg_catalog.pg_namespace,pg_catalog.pg_class,pg_catalog.pg_type,pg_catalog.pg_namespace"),
        ("information_schema.views", "pg_catalog.pg_namespace,pg_catalog.pg_class,pg_catalog.pg_trigger,pg_catalog.pg_trigger,pg_catalog.pg_trigger"),
    ] {
        let relation = SystemRelation::from_qualified_name(name).unwrap();
        let actual = relation.view_sources().iter().map(|source| source.qualified_name()).collect::<Vec<_>>().join(",");
        assert_eq!(actual, expected, "{name}");
    }
}

#[test]
fn system_identities_are_unique_and_reference_graph_is_closed_and_acyclic() {
    fn visit(relation: SystemRelation, ancestors: &mut Vec<SystemRelation>) {
        assert!(!ancestors.contains(&relation), "cycle at {relation:?}");
        ancestors.push(relation);
        for source in relation.view_sources() {
            assert_eq!(
                SystemRelation::from_qualified_name(&source.qualified_name()),
                Some(*source)
            );
            visit(*source, ancestors);
        }
        ancestors.pop();
    }
    let mut oids = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for relation in SystemRelation::all() {
        assert!(oids.insert(relation.oid()));
        assert!(ids.insert(relation.object_id()));
        assert_ne!(relation.object_id(), [0; 16]);
        if relation.relation_kind() == RelationKind::Table {
            assert_eq!(relation.view_sources().len(), 0);
        }
        visit(relation, &mut Vec::new());
    }
    assert_eq!(SystemRelation::at("pg_catalog", "PG_AUTHID"), None);
    assert_eq!(SystemRelation::from_qualified_name("pg_authid"), None);
    assert_eq!(
        SystemRelation::Projected(crate::catalog::VirtualRelation::PgAuthid).oid(),
        1260
    );
    assert_eq!(SystemRelation::PgSequence.oid(), 2224);
}

#[test]
fn metadata_and_statistics_catalog_descriptors_match_postgresql_18() {
    let reference: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/pg_catalog_metadata_and_statistics_oracle.expected.json"
    )))
    .unwrap();
    let expected = reference["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["id"] == "column_types")
        .unwrap()["results"][0]["rows"]
        .clone();
    let mut descriptors: Vec<_> = crate::catalog::catalog_descriptors()
        .filter(|descriptor| {
            matches!(
                descriptor.relation,
                VirtualRelation::PgAggregate
                    | VirtualRelation::PgStatistic
                    | VirtualRelation::PgInitPrivs
                    | VirtualRelation::PgGroup
                    | VirtualRelation::PgStats
                    | VirtualRelation::PgAvailableExtensions
                    | VirtualRelation::PgAvailableExtensionVersions
            )
        })
        .collect();
    descriptors.sort_by_key(|descriptor| descriptor.relation.oid());
    assert_eq!(descriptors.len(), 7);
    let mut rows = Vec::new();
    for descriptor in descriptors {
        for (index, (name, ty)) in descriptor.relation.schema().into_iter().enumerate() {
            rows.push(vec![
                descriptor.relation.oid().to_string(),
                (index + 1).to_string(),
                name,
                crate::catalog::type_metadata::pg_type_oid(&ty).to_string(),
                if descriptor.attribute_is_required(index) {
                    "t"
                } else {
                    "f"
                }
                .to_owned(),
                "f".into(),
            ]);
        }
    }
    assert_eq!(serde_json::json!(rows), expected);
}

#[test]
fn system_security_preserves_public_settings_updates_and_private_role_catalogs() {
    use crate::catalog::{
        roles::RoleDefinition,
        security::table::{role_has_table_privilege, TableACLPrivilege},
    };

    let mut reader = RoleDefinition::bootstrap();
    reader.name = "reader".into();
    reader.oid = 20_001;
    reader.object_id = [1; 16];
    reader.attributes.clear();
    let mut roles = RoleDefinitions::initial_catalog();
    roles.insert(reader.name.clone(), reader).unwrap();
    for relation in SystemRelation::all() {
        let security = relation.bootstrap_security().resolve(&roles).unwrap();
        for privilege in TableACLPrivilege::ALL {
            assert!(role_has_table_privilege(
                &security,
                "uqa",
                privilege,
                &roles,
                &RoleMemberships::new()
            ));
            let expected = (privilege == TableACLPrivilege::Select
                && !matches!(
                    relation,
                    SystemRelation::PgSubscription
                        | SystemRelation::Projected(
                            VirtualRelation::PgAuthid
                                | VirtualRelation::PgLargeObject
                                | VirtualRelation::PgShadow
                                | VirtualRelation::PgUserMapping
                                | VirtualRelation::PgConfig
                                | VirtualRelation::PgFileSettings
                                | VirtualRelation::PgReplicationOriginStatus
                                | VirtualRelation::PgHBAFileRules
                                | VirtualRelation::PgIdentFileMappings
                                | VirtualRelation::PgStatistic
                                | VirtualRelation::PgStatisticExtData
                                | VirtualRelation::PgBackendMemoryContexts
                                | VirtualRelation::PgShmemAllocations
                                | VirtualRelation::PgShmemAllocationsNUMA
                                | VirtualRelation::PgAIOs
                                | VirtualRelation::AGGraph
                                | VirtualRelation::AGLabel
                        )
                ))
                || (privilege == TableACLPrivilege::Update
                    && relation == SystemRelation::Projected(VirtualRelation::PgSettings));
            assert_eq!(
                role_has_table_privilege(
                    &security,
                    "reader",
                    privilege,
                    &roles,
                    &RoleMemberships::new()
                ),
                expected,
                "{relation:?} {privilege:?}"
            );
        }
    }
}

#[test]
fn projected_row_descriptors_match_postgresql() {
    let reference = include_str!("../../../../../tests/parity/pg18/catalog_row_types.tsv");
    let expected: std::collections::BTreeMap<_, _> = reference
        .lines()
        .skip(1)
        .map(|line| {
            let fields: [&str; 5] = line.split('\t').collect::<Vec<_>>().try_into().unwrap();
            (fields[0], fields)
        })
        .collect();
    for descriptor in crate::catalog::catalog_descriptors() {
        // Apache AGE allocates its row and array OIDs during installation.
        // Compare their references in the extension catalog test.
        if descriptor.relation.namespace() == crate::catalog::AG_CATALOG_SCHEMA {
            let name = descriptor.relation.name();
            assert_eq!(
                descriptor.row_type,
                crate::catalog::ag_catalog_type_oid(name)
            );
            assert_eq!(
                descriptor.array_type,
                crate::catalog::ag_catalog_type_oid(&format!("_{name}"))
            );
            continue;
        }
        let name = descriptor.relation.name();
        let [_, relation, row, array, required] = expected[name];
        assert_eq!(
            descriptor.relation.oid(),
            relation.parse::<i64>().unwrap(),
            "{name}"
        );
        assert_eq!(descriptor.row_type, row.parse::<u32>().unwrap(), "{name}");
        assert_eq!(
            descriptor.array_type,
            array.parse::<u32>().unwrap(),
            "{name}"
        );
        for (index, flag) in required.bytes().enumerate() {
            assert_eq!(
                descriptor.attribute_is_required(index),
                flag == b't',
                "{name} attribute {}",
                index + 1
            );
        }
    }
}
