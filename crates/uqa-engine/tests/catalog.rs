//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Consolidated catalog, DDL, and mutation integration tests.

#[path = "catalog/active_io.rs"]
mod active_io;
#[path = "catalog/alter_column_diagnostics.rs"]
mod alter_column_diagnostics;
#[path = "catalog/alter_type_dependents.rs"]
mod alter_type_dependents;
#[path = "catalog/analyzer_revisions.rs"]
mod analyzer_revisions;
#[path = "catalog/attached_relation.rs"]
mod attached_relation;
#[path = "catalog/backend_activity.rs"]
mod backend_activity;
#[path = "catalog/backend_memory.rs"]
mod backend_memory;
#[path = "catalog/capability_boundaries.rs"]
mod capability_boundaries;
#[path = "catalog/catalog_dependencies.rs"]
mod catalog_dependencies;
#[path = "catalog/catalog_oid_order.rs"]
mod catalog_oid_order;
#[path = "catalog/configuration_parameters.rs"]
mod configuration_parameters;
#[path = "catalog/constraint_index_adoption.rs"]
mod constraint_index_adoption;
#[path = "catalog/constraint_violation_reports.rs"]
mod constraint_violation_reports;
#[path = "catalog/deferrable_keys.rs"]
mod deferrable_keys;
#[path = "catalog/diagnostic_fields.rs"]
mod diagnostic_fields;
#[path = "catalog/drop_dependencies.rs"]
mod drop_dependencies;
#[path = "catalog/event_definitions.rs"]
mod event_definitions;
#[path = "catalog/foreign_user_mappings.rs"]
mod foreign_user_mappings;
#[path = "catalog/function_sqlbody.rs"]
mod function_sqlbody;
#[path = "catalog/function_statistics.rs"]
mod function_statistics;
#[path = "catalog/heap_positions.rs"]
mod heap_positions;
#[path = "catalog/large_objects.rs"]
mod large_objects;
#[path = "catalog/legacy_type_names.rs"]
mod legacy_type_names;
#[path = "catalog/lock_status.rs"]
mod lock_status;
#[path = "catalog/log_sequence_numbers.rs"]
mod log_sequence_numbers;
#[path = "catalog/object_address.rs"]
mod object_address;
#[path = "catalog/pg18_constraint_lifecycle.rs"]
mod pg18_constraint_lifecycle;
#[path = "catalog/predefined_roles.rs"]
mod predefined_roles;
#[path = "catalog/publications.rs"]
mod publications;
#[path = "catalog/regcollation.rs"]
mod regcollation;
#[path = "catalog/relation_creation_namespaces.rs"]
mod relation_creation_namespaces;
#[path = "catalog/relation_statistics.rs"]
mod relation_statistics;
#[path = "catalog/replication_origins.rs"]
mod replication_origins;
#[path = "catalog/role_settings.rs"]
mod role_settings;
#[path = "catalog/schema_rename.rs"]
mod schema_rename;
#[path = "catalog/shared_memory.rs"]
mod shared_memory;
#[path = "catalog/subscriptions.rs"]
mod subscriptions;
#[path = "catalog/text_search.rs"]
mod text_search;
#[path = "catalog/wait_events.rs"]
mod wait_events;

#[path = "catalog/partition_constraints.rs"]
mod partition_constraints;
#[path = "catalog/row_security.rs"]
mod row_security;
#[path = "catalog/security_labels.rs"]
mod security_labels;
#[path = "catalog/server_configuration.rs"]
mod server_configuration;
#[path = "catalog/shared_descriptions.rs"]
mod shared_descriptions;
#[path = "sql_analyze_persistence.rs"]
mod sql_analyze_persistence;
#[path = "sql_analyzer_ddl.rs"]
mod sql_analyzer_ddl;
#[path = "sql_analyzer_lifecycle.rs"]
mod sql_analyzer_lifecycle;
#[path = "sql_check_fk_default.rs"]
mod sql_check_fk_default;
#[path = "sql_ctas.rs"]
mod sql_ctas;
#[path = "sql_ddl.rs"]
mod sql_ddl;
#[path = "sql_ddl_dependencies.rs"]
mod sql_ddl_dependencies;
#[path = "sql_ddl_extensions.rs"]
mod sql_ddl_extensions;
#[path = "sql_extended_ddl.rs"]
mod sql_extended_ddl;
#[path = "sql_foreign_ddl.rs"]
mod sql_foreign_ddl;
#[path = "sql_generated_columns.rs"]
mod sql_generated_columns;
#[path = "sql_index_catalog_lifecycle.rs"]
mod sql_index_catalog_lifecycle;
#[path = "sql_information_schema.rs"]
mod sql_information_schema;
#[path = "sql_merge.rs"]
mod sql_merge;
#[path = "catalog/sql_notifications.rs"]
mod sql_notifications;
#[path = "sql_on_conflict.rs"]
mod sql_on_conflict;
#[path = "sql_point_update.rs"]
mod sql_point_update;
#[path = "sql_referential_actions.rs"]
mod sql_referential_actions;
#[path = "sql_rejected_ddl_lifecycle.rs"]
mod sql_rejected_ddl_lifecycle;
#[path = "catalog/sql_relation_forms.rs"]
mod sql_relation_forms;
#[path = "catalog/sql_relation_hierarchy.rs"]
mod sql_relation_hierarchy;
#[path = "catalog/sql_rules.rs"]
mod sql_rules;
#[path = "sql_sequences.rs"]
mod sql_sequences;
#[path = "sql_set_search_path.rs"]
mod sql_set_search_path;
#[path = "sql_show_discard.rs"]
mod sql_show_discard;
#[path = "catalog/sql_triggers.rs"]
mod sql_triggers;
#[path = "catalog/sql_type_migration_temporal.rs"]
mod sql_type_migration_temporal;
#[path = "sql_types.rs"]
mod sql_types;
#[path = "sql_unique_constraint.rs"]
mod sql_unique_constraint;
#[path = "sql_update_delete.rs"]
mod sql_update_delete;
#[path = "sql_update_delete_coverage.rs"]
mod sql_update_delete_coverage;
#[path = "sql_update_from_delete_using.rs"]
mod sql_update_from_delete_using;
#[path = "sql_value_index.rs"]
mod sql_value_index;
#[path = "sql_views.rs"]
mod sql_views;
#[path = "catalog/table_placement.rs"]
mod table_placement;
#[path = "catalog/temporary_namespace_oids.rs"]
mod temporary_namespace_oids;
#[path = "catalog/timezones.rs"]
mod timezones;

#[path = "catalog/sql_schema_authorization.rs"]
mod sql_schema_authorization;

/// Compare every ordered catalog row against the SHA-256 of the `PostgreSQL` `COPY` text stream.
fn verify_catalog_copy(engine: &uqa_engine::Engine, transcript: &str) {
    use sha2::{Digest, Sha256};
    let reference: serde_json::Value = serde_json::from_str(transcript).unwrap();
    if let Some(setup) = reference.get("setup") {
        engine.sql(setup.as_str().unwrap(), &[]).unwrap();
    }
    for catalog in reference["catalogs"].as_array().unwrap() {
        let query = catalog["sql"].as_str().unwrap();
        let mut output = Vec::new();
        let count = engine
            .copy_to(&format!("COPY ({query}) TO STDOUT"), &mut output)
            .unwrap();
        assert_eq!(count, catalog["rows"].as_u64().unwrap(), "{query}");
        assert_eq!(
            format!("{:x}", Sha256::digest(&output)),
            catalog["sha256"].as_str().unwrap(),
            "{query}"
        );
    }
}
