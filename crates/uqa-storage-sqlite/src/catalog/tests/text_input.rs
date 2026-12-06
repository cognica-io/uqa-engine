//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{ManagedConnection, SQLiteKeyValueStorage, SQLiteStorageProvider};
use uqa_storage::PersistentStorageProvider;

#[test]
fn sqlite_native_path_index_owner_reads_bound_physical_rows_and_preserve_private_state() {
    let provider = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    let physical = uqa_storage::key_value::conformance::verify_controlled_path_index_owner_reads(
        provider.open_session().unwrap(),
        true,
    )
    .unwrap();
    eprintln!(
        "physical path owner key {} bytes, value {} bytes",
        physical.maximum_key_bytes, physical.maximum_value_bytes
    );
}

#[test]
fn sqlite_key_value_path_index_owner_reads_bound_physical_rows_and_preserve_private_state() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    let physical = uqa_storage::key_value::conformance::verify_controlled_path_index_owner_reads(
        provider.open_session().unwrap(),
        false,
    )
    .unwrap();
    eprintln!(
        "physical path owner key {} bytes, value {} bytes",
        physical.maximum_key_bytes, physical.maximum_value_bytes
    );
}

#[test]
fn serialized_path_owner_reads_only_the_selected_graph_column() {
    use uqa_storage::catalog::input::CatalogInputLimits;
    use uqa_storage::read_control::StorageReadControl;

    let session = serialized_session();
    let catalog = &session.catalog;
    catalog.initialize_storage().unwrap();
    let graph = "한글";
    let index = "owner\0경로";
    let definition = format!("[[\"{}\"]]", "edge".repeat(1024));
    catalog.save_named_graph(graph).unwrap();
    catalog.save_path_index(index, &definition).unwrap();
    catalog
        .finish_path_index_data(index, graph, &definition)
        .unwrap();
    let control = StorageReadControl::with_limit(1024);
    let limits = CatalogInputLimits {
        maximum_key_bytes: index.len(),
        maximum_value_bytes: graph.len(),
    };
    assert_eq!(
        catalog
            .path_index_graph_with_control(index, limits, &control)
            .unwrap()
            .as_deref()
            .map(String::as_str),
        Some(graph),
    );
    let too_small = CatalogInputLimits {
        maximum_value_bytes: graph.len() - 1,
        ..limits
    };
    assert!(matches!(
        catalog.path_index_graph_with_control(index, too_small, &control),
        Err(uqa_storage::StorageBackendError::Memory(_))
    ));
}

#[test]
fn sqlite_native_analyzer_input_preserves_bindings_labels_and_selected_generations() {
    let provider = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    uqa_storage::key_value::conformance::verify_catalog_analyzer_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_analyzer_input_preserves_bindings_labels_and_selected_generations() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_catalog_analyzer_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_graph_name_input_preserves_private_membership_and_retirement() {
    let provider = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    uqa_storage::key_value::conformance::verify_catalog_graph_name_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_graph_name_input_preserves_private_membership_and_retirement() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_catalog_graph_name_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_foreign_table_input_preserves_private_rows_acls_and_retirement() {
    let provider = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    uqa_storage::key_value::conformance::verify_catalog_foreign_table_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_foreign_table_input_preserves_private_rows_acls_and_retirement() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_catalog_foreign_table_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_schema_input_preserves_private_rows_order_and_retirement() {
    let provider = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    uqa_storage::key_value::conformance::verify_catalog_schema_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_schema_input_preserves_private_rows_order_and_retirement() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_catalog_schema_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_integer_key_mapping_preserves_markers_and_retained_controls() {
    let provider = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    uqa_storage::key_value::conformance::verify_integer_key_mapping_input(
        &provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_integer_key_mapping_preserves_markers_and_retained_controls() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_integer_key_mapping_input(
        &provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_table_metadata_preserves_identity_reservations_and_read_limits() {
    let provider = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    uqa_storage::key_value::conformance::verify_table_metadata_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_table_metadata_preserves_identity_reservations_and_read_limits() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_table_metadata_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

fn serialized_session() -> uqa_storage::PersistentStorageSession {
    let connection = ManagedConnection::open_in_memory().unwrap();
    uqa_storage::PersistentStorageSession::new(
        std::sync::Arc::new(crate::Catalog::open(connection.clone()).unwrap()),
        std::sync::Arc::new(crate::SQLiteStorageBackend::new(connection)),
    )
}

#[test]
fn serialized_metadata_reads_preserve_private_text_and_original_allowance() {
    uqa_storage::key_value::conformance::verify_controlled_metadata_reads(serialized_session())
        .unwrap();
}

#[test]
fn serialized_tuple_floor_reads_each_catalog_record_encoding() {
    use uqa_storage::document_store::identifiers::DocumentIdNamespace;
    use uqa_storage::read_control::StorageReadControl;

    let native = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    let key_value = SQLiteKeyValueStorage::open_in_memory().unwrap();
    let owner = DocumentIdNamespace {
        object: [1; 16],
        generation: [2; 16],
    };
    let location = uqa_storage::TupleLocation::new(27, 3).unwrap();
    for session in [
        serialized_session(),
        native.open_session().unwrap(),
        key_value.open_session().unwrap(),
    ] {
        let catalog = session.catalog.as_ref();
        catalog.initialize_storage().unwrap();
        let control = StorageReadControl::with_limit(64 << 10);
        assert_eq!(owner.serialized_tuple_end(catalog, &control).unwrap(), None);
        owner.seed_serialized_tuple_end(catalog, location).unwrap();
        assert_eq!(
            owner.serialized_tuple_end(catalog, &control).unwrap(),
            Some(location)
        );
        assert_eq!(control.memory().used(), 0);
        assert!(matches!(
            owner.serialized_tuple_end(catalog, &StorageReadControl::with_limit(0)),
            Err(uqa_storage::StorageBackendError::Memory(_))
        ));
    }
}

#[test]
fn sqlite_native_metadata_reads_preserve_private_text_and_original_allowance() {
    let provider = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    uqa_storage::key_value::conformance::verify_controlled_metadata_reads(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_metadata_reads_preserve_private_text_and_original_allowance() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_controlled_metadata_reads(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_catalog_table_load_assembles_original_private_definitions_and_replacements() {
    let provider = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    uqa_storage::key_value::conformance::verify_catalog_table_load(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_catalog_table_load_assembles_original_private_definitions_and_replacements() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_catalog_table_load(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_catalog_table_input_retains_private_definitions_and_acl_replacements() {
    let connection = ManagedConnection::open_in_memory().unwrap();
    let provider = SQLiteStorageProvider::new(connection);
    uqa_storage::key_value::conformance::verify_catalog_table_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_catalog_table_input_retains_private_definitions_and_acl_replacements() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_catalog_table_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_catalog_index_input_retains_original_definitions_and_private_membership() {
    let connection = ManagedConnection::open_in_memory().unwrap();
    let provider = SQLiteStorageProvider::new(connection);
    uqa_storage::key_value::conformance::verify_catalog_index_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_catalog_index_input_retains_original_definitions_and_private_membership() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_catalog_index_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_catalog_text_input_retains_private_rows_and_source_lifetime() {
    let connection = ManagedConnection::open_in_memory().unwrap();
    let provider = SQLiteStorageProvider::new(connection);
    uqa_storage::key_value::conformance::verify_catalog_text_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_catalog_index_load_preserves_complete_order_and_terminal_ownership() {
    let connection = ManagedConnection::open_in_memory().unwrap();
    let provider = SQLiteStorageProvider::new(connection);
    uqa_storage::key_value::conformance::verify_catalog_index_load(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_catalog_index_load_preserves_complete_order_and_terminal_ownership() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_catalog_index_load(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_catalog_text_input_retains_private_rows_and_source_lifetime() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_catalog_text_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_catalog_statistics_input_retains_original_values_and_private_membership() {
    let provider = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    uqa_storage::key_value::conformance::verify_catalog_statistics_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_catalog_statistics_input_retains_original_values_and_private_membership() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_catalog_statistics_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_native_sequence_input_preserves_definitions_values_order_and_retirement() {
    let provider = SQLiteStorageProvider::new(ManagedConnection::open_in_memory().unwrap());
    uqa_storage::key_value::conformance::verify_catalog_sequence_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}

#[test]
fn sqlite_key_value_sequence_input_preserves_definitions_values_order_and_retirement() {
    let provider = SQLiteKeyValueStorage::open_in_memory().unwrap();
    uqa_storage::key_value::conformance::verify_catalog_sequence_input(
        provider.open_session().unwrap(),
    )
    .unwrap();
}
