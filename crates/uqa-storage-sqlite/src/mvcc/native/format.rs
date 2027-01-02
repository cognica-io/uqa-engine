//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Atomic conversion of the current native catalog into a guarded materialization and its MVCC baseline.

use rusqlite::{params, Connection, OptionalExtension};
use uqa_storage::{
    mvcc::{CommitSequence, DatabaseId, VersionError},
    read_control::StorageReadControl,
};

use super::{
    capture, graph_lookup, invalid, owners, physical, NativeMapping, NativeRecord,
    NativeRecordFamily as Family, NativeRecordNamespace,
};
use crate::mvcc::{codec, schema, write, PhysicalResult};

mod graph_lookup_upgrade;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(super) mod image;
mod occurrence_accelerators;
mod physical_tuple_directory;

const FORMAT_TABLE: &str = "_uqa_mvcc_native_format";
pub(super) const NATIVE_CATALOG_VERSION: u16 = 49;
const RECORD_NAMESPACE_VERSION: u32 = 9;

fn format_definition(version: u32) -> String {
    let namespace = if version >= RECORD_NAMESPACE_VERSION {
        ", record_namespace BLOB NOT NULL CHECK(typeof(record_namespace) = 'blob' AND length(record_namespace) = 16)"
    } else {
        ""
    };
    format!("CREATE TABLE {FORMAT_TABLE} (singleton INTEGER PRIMARY KEY CHECK(singleton = 1), format INTEGER NOT NULL CHECK(format = {version}), catalog_version INTEGER NOT NULL CHECK(catalog_version = {NATIVE_CATALOG_VERSION}){namespace})")
}

const TUPLE_LOCATION_VERSION: u32 = 20;
const TUPLE_COMMAND_VERSION: u32 = 21;
pub(super) const TUPLE_MARK_VERSION: u32 = 22;
const MULTIXACT_VERSION: u32 = 23;
const MODEL_RECORDS_VERSION: u32 = 24;
const INDEX_ROOT_VERSION: u32 = 25;
const HEAP_RETIREMENT_VERSION: u32 = 26;
const VECTOR_SUMS_VERSION: u32 = 27;
const DOCUMENT_FIELDS_VERSION: u32 = 28;
pub(in crate::mvcc) const CURRENT_VERSION: u32 = DOCUMENT_FIELDS_VERSION;
const SIGNED_PATH_IDS_VERSION: u32 = 19;
/// The first format whose lookup keys order as their values do, so that one interval of them holds a range.
const ORDERED_KEYS_VERSION: u32 = 18;
const STORED_EQUALITY_KEYS_VERSION: u32 = 17;
/// The earliest compatible native record image. Later formats changed the physical lookup keys and the path-pair table constraints while preserving the record encoding.
pub(super) const RECORD_IMAGE_VERSION: u32 = STORED_EQUALITY_KEYS_VERSION;
const EQUALITY_INDEX_VERSION: u32 = 16;
const FOREIGN_SERVER_METADATA_VERSION: u32 = 15;

/// The first format that keeps sequence value state in value records of its own.
const SEQUENCE_VALUES_VERSION: u32 = 14;

#[cfg(test)]
mod tests;

const TABLES: [(&str, &str); 3] = [
    ("_uqa_mvcc_native_owners", "CREATE TABLE _uqa_mvcc_native_owners (name TEXT PRIMARY KEY NOT NULL, object_id BLOB NOT NULL CHECK(typeof(object_id) = 'blob' AND length(object_id) = 16 AND object_id != zeroblob(16)), generation BLOB NOT NULL CHECK(typeof(generation) = 'blob' AND length(generation) = 16 AND generation != zeroblob(16)), catalog_owned INTEGER NOT NULL CHECK(catalog_owned IN (0, 1))) WITHOUT ROWID"),
    ("_uqa_mvcc_native_expected", "CREATE TABLE _uqa_mvcc_native_expected (family INTEGER NOT NULL, physical_key BLOB NOT NULL, old_key BLOB, new_key BLOB, new_value BLOB, PRIMARY KEY(family, physical_key), CHECK((new_key IS NULL) = (new_value IS NULL))) WITHOUT ROWID"),
    ("_uqa_mvcc_native_changes", "CREATE TABLE _uqa_mvcc_native_changes (family INTEGER NOT NULL, physical_key BLOB NOT NULL, PRIMARY KEY(family, physical_key)) WITHOUT ROWID"),
];
const OWNER_INDEX: &str =
    "CREATE UNIQUE INDEX _uqa_mvcc_native_owner_identity ON _uqa_mvcc_native_owners(object_id)";

/// Record families introduced with an empty physical table. Families requiring a backfill install it as part of their own format transition.
pub(super) const PROVIDER_TABLES: &[(u32, Family, &str)] = &[
    (10, Family::DiskANNRecords, super::diskann::SQL),
    (11, Family::VectorOrigins, super::diskann::ORIGINS_SQL),
    (12, Family::VectorChanges, super::diskann::CHANGES_SQL),
    (
        13,
        super::populations::schema::TABLES[0].0,
        super::populations::schema::TABLES[0].1,
    ),
    (
        13,
        super::populations::schema::TABLES[1].0,
        super::populations::schema::TABLES[1].1,
    ),
    (
        TUPLE_MARK_VERSION,
        Family::TupleMarks,
        super::tuple_marks::SQL,
    ),
    (MULTIXACT_VERSION, Family::MultiXacts, super::multixact::SQL),
    (
        MODEL_RECORDS_VERSION,
        Family::ModelRecords,
        super::model_records::SQL,
    ),
    (
        HEAP_RETIREMENT_VERSION,
        Family::RetiredHeaps,
        super::heap::SQL,
    ),
    (
        VECTOR_SUMS_VERSION,
        Family::VectorSums,
        super::vector_sums::SQL,
    ),
];

pub(in crate::mvcc) fn present(connection: &Connection) -> PhysicalResult<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name GLOB '_uqa_mvcc_native_*')",
        [],
        |row| row.get(0),
    )?)
}

pub(in crate::mvcc) fn reject_mapped(connection: &Connection) -> PhysicalResult<()> {
    if present(connection)? {
        return Err(
            invalid("native records require their materializing persistence adapter").into(),
        );
    }
    Ok(())
}

pub(in crate::mvcc) fn check_mapping(
    connection: &Connection,
    native: Option<NativeRecordNamespace>,
) -> PhysicalResult<()> {
    let Some(expected) = native else {
        return reject_mapped(connection);
    };
    check_mapping_version(connection, CURRENT_VERSION)?;
    if namespace(connection)? != expected {
        return Err(invalid("native record namespace changed").into());
    }
    Ok(())
}

fn namespace(connection: &Connection) -> PhysicalResult<NativeRecordNamespace> {
    let mut statement = connection.prepare_cached(
        "SELECT record_namespace FROM _uqa_mvcc_native_format WHERE singleton = 1",
    )?;
    let mut rows = statement.query([])?;
    let row = rows
        .next()?
        .ok_or_else(|| invalid("missing native record namespace"))?;
    Ok(NativeRecordNamespace(codec::identity(codec::bytes(
        row, 0,
    )?)?))
}

/// A pending history restore already has its stable namespace; validate it without reopening normal record access.
pub(in crate::mvcc) fn validate_restoration(connection: &Connection) -> PhysicalResult<()> {
    validate_format(connection, CURRENT_VERSION)?;
    check_mapping_version(connection, CURRENT_VERSION)?;
    namespace(connection)?;
    Ok(())
}

fn insert_format(connection: &Connection, namespace: DatabaseId) -> PhysicalResult<()> {
    connection.execute(
        "INSERT INTO _uqa_mvcc_native_format VALUES (1, ?1, ?2, ?3)",
        params![
            CURRENT_VERSION,
            NATIVE_CATALOG_VERSION,
            namespace.as_bytes().as_slice()
        ],
    )?;
    Ok(())
}

fn check_mapping_version(connection: &Connection, version: u32) -> PhysicalResult<()> {
    let valid: bool = connection.prepare_cached("SELECT (SELECT count(*) = 1 FROM _uqa_mvcc_native_format WHERE singleton = 1 AND format = ?1 AND catalog_version = ?2) AND (SELECT value = CAST(?2 AS TEXT) FROM _metadata WHERE key = 'schema_version') AND NOT EXISTS(SELECT 1 FROM _uqa_mvcc_native_expected) AND NOT EXISTS(SELECT 1 FROM _uqa_mvcc_native_changes)")?.query_row([version, u32::from(NATIVE_CATALOG_VERSION)], |row| row.get(0))?;
    if !valid {
        return Err(
            invalid("incomplete native record format or unfinished materialization").into(),
        );
    }
    Ok(())
}

fn prepare_catalog_sources(
    connection: &Connection,
    control: &StorageReadControl,
) -> PhysicalResult<()> {
    crate::Catalog::promote_legacy_graph_catalog(connection)?;
    super::standalone_graph::import_sources(connection, control)?;
    // Bootstrap or upgrade the catalog inside the same physical transaction as conversion. A failed baseline import leaves the original file and schema intact.
    crate::Catalog::migrate_storage_in(connection)?;
    crate::Catalog::prepare_native_fts_sources(connection)?;
    let source: Option<bool> = connection
        .query_row(
            "SELECT value = ?1 FROM _metadata WHERE key = 'schema_version'",
            [crate::catalog::CURRENT_SCHEMA_VERSION.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if source != Some(true) {
        return Err(
            invalid("native mapping requires the current initialized physical catalog").into(),
        );
    }
    Ok(())
}

pub(in crate::mvcc) fn initialize(
    source: &crate::ManagedConnection,
    connection: &Connection,
    control: &StorageReadControl,
) -> PhysicalResult<NativeMapping> {
    control.cancellation().check().map_err(VersionError::from)?;
    let _permit = crate::mvcc::admission::permit(connection, control)?;
    let transaction = crate::mvcc::admission::begin(connection, control)?;
    let mapping = initialize_from_catalog(&transaction, Some(source), control)?;
    crate::mvcc::admission::commit(transaction, control)?;
    Ok(mapping)
}

pub(in crate::mvcc) fn initialize_in(
    transaction: &Connection,
    control: &StorageReadControl,
) -> PhysicalResult<NativeMapping> {
    initialize_from_catalog(transaction, None, control)
}

pub(in crate::mvcc) fn initialize_from_catalog(
    transaction: &Connection,
    source: Option<&crate::ManagedConnection>,
    control: &StorageReadControl,
) -> PhysicalResult<NativeMapping> {
    control.cancellation().check().map_err(VersionError::from)?;
    if transaction.is_autocommit() {
        return Err(invalid("native baseline import requires an owning transaction").into());
    }
    if present(transaction)? {
        let mapping = reopen(transaction, control, false)?;
        control.cancellation().check().map_err(VersionError::from)?;
        return Ok(mapping);
    }
    prepare_catalog_sources(transaction, control)?;
    install_equality_projection(transaction)?;
    let identity = schema::initialize_in(transaction)?.identity;
    let header = codec::header(transaction, identity)?;
    let populated: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM _uqa_mvcc_heads) OR EXISTS(SELECT 1 FROM _uqa_mvcc_versions) OR EXISTS(SELECT 1 FROM _uqa_mvcc_transactions) OR EXISTS(SELECT 1 FROM _uqa_mvcc_runs)", [], |row| row.get(0))?;
    if header.key_value_mapping
        || header.allocated != 0
        || header.sequence.as_u64() != 0
        || populated
    {
        return Err(
            invalid("cannot merge native catalog rows into an existing record history").into(),
        );
    }
    // Older catalogs could install their generic cache triggers on raw record tables. Internal persistence bookkeeping must never change the logical cache generations.
    for (table, _) in schema::TABLES {
        for action in ["INSERT", "UPDATE", "DELETE"] {
            transaction.execute_batch(&format!(
                "DROP TRIGGER IF EXISTS uqa_cache_{table}_{action}"
            ))?;
        }
    }
    create_provider_tables(transaction)?;
    physical_tuple_directory::import(transaction, source, control)?;
    occurrence_accelerators::create(transaction)?;
    occurrence_accelerators::import(transaction, control)?;
    crate::Catalog::upgrade_metadata_cache_triggers(transaction)?;
    install_heap_revisions(transaction)?;
    validate_layouts(transaction, CURRENT_VERSION)?;
    validate_cache_triggers(transaction, CURRENT_VERSION)?;
    owners::seed(transaction, control)?;
    super::sequences::validate_source(transaction)?;
    // Sequence definitions now have their identities; their value state moves into value records keyed by them.
    super::sequence_values::seed(transaction)?;
    super::vector_sums::seed(transaction, control)?;
    graph_lookup::seed(transaction, control)?;
    transaction.execute(
        "UPDATE _metadata SET value = ?1 WHERE key = 'schema_version'",
        [NATIVE_CATALOG_VERSION.to_string()],
    )?;
    let baseline = CommitSequence::from_u64(1);
    for family in Family::all() {
        physical::visit(transaction, family.layout(), control, |values| {
            if family == Family::Documents {
                super::document_fields::publish(
                    transaction,
                    values[0],
                    values[1],
                    values[2],
                    control,
                )?;
            }
            if family == Family::Metadata {
                physical_tuple_directory::import_allocation_record(transaction, values)?;
            }
            let owner = owners::for_row(transaction, identity, family, values, control)?;
            let record = NativeRecord::encode(family, owner, values, control)?;
            owners::validate(
                transaction,
                identity,
                super::NativeRecordIdentity::new(family, owner)?,
                values,
                control,
            )?;
            write::stage_record(
                transaction,
                record.key(),
                Some(record.row()),
                baseline,
                control,
            )
        })?;
    }
    transaction.execute(
        "UPDATE _uqa_mvcc_metadata SET sequence = ?1, catalog_sequence = NULL WHERE singleton = 1",
        params![baseline.as_u64().to_be_bytes().as_slice()],
    )?;
    insert_format(transaction, identity)?;
    install_guards(transaction)?;
    super::standalone_graph::install_legacy_guards(transaction, control)?;
    let invalid_foreign_key = transaction
        .prepare("PRAGMA foreign_key_check")?
        .query([])?
        .next()?
        .is_some();
    if invalid_foreign_key {
        return Err(invalid("native source catalog violates a physical foreign key").into());
    }
    control.cancellation().check().map_err(VersionError::from)?;
    Ok(NativeMapping {
        identity,
        namespace: NativeRecordNamespace(identity),
    })
}

/// Create the provider-owned tables of the current format, which hold no catalog rows of their own when a catalog is converted.
fn create_provider_tables(transaction: &Connection) -> PhysicalResult<()> {
    transaction.execute_batch(&format_definition(CURRENT_VERSION))?;
    for (_, sql) in TABLES {
        transaction.execute_batch(sql)?;
    }
    transaction.execute_batch(OWNER_INDEX)?;
    super::document_fields::schema::install(transaction)?;
    transaction.execute_batch(graph_lookup::SQL)?;
    transaction.execute_batch(super::occurrence_guards::SQL)?;
    transaction.execute_batch(super::vector_guards::SQL)?;
    for &(_, _, sql) in PROVIDER_TABLES {
        transaction.execute_batch(sql)?;
    }
    transaction.execute_batch(super::sequence_values::SQL)?;
    Ok(())
}

/// Upgrade a pending restore only inside the restore owner's existing transaction, preserving its durable intent and stable data namespace.
pub(in crate::mvcc) fn initialize_restoration(
    connection: &Connection,
    control: &StorageReadControl,
) -> PhysicalResult<NativeMapping> {
    control.cancellation().check().map_err(VersionError::from)?;
    if connection.is_autocommit() || !present(connection)? {
        return Err(invalid(
            "native restoration requires an existing mapping and owning transaction",
        )
        .into());
    }
    let mapping = reopen(connection, control, true)?;
    control.cancellation().check().map_err(VersionError::from)?;
    Ok(mapping)
}

fn stored_version(connection: &Connection) -> PhysicalResult<u32> {
    let version: Option<u32> = connection
        .query_row(
            "SELECT format FROM _uqa_mvcc_native_format WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    version
        .filter(|version| (1..=CURRENT_VERSION).contains(version))
        .ok_or_else(|| invalid("missing or unsupported native materialization format").into())
}

fn record_history(connection: &Connection, restoring: bool) -> PhysicalResult<DatabaseId> {
    if restoring {
        schema::initialize_restoration(connection)?;
        let (identity, header, pending) = codec::restoration_header(connection)?;
        if pending.is_none() || header.key_value_mapping {
            return Err(invalid("native restoration requires a pending native history").into());
        }
        return Ok(identity);
    }
    let initialized = schema::initialize_in(connection)?;
    if initialized.created {
        return Err(invalid("native mapping has no record history format").into());
    }
    if codec::header(connection, initialized.identity)?.key_value_mapping {
        return Err(invalid("mixed native and KeyValue mappings").into());
    }
    Ok(initialized.identity)
}

fn reopen(
    connection: &Connection,
    control: &StorageReadControl,
    restoring: bool,
) -> PhysicalResult<NativeMapping> {
    crate::Catalog::upgrade_metadata_cache_triggers(connection)?;
    let version = stored_version(connection)?;
    validate_format(connection, version)?;
    let identity = record_history(connection, restoring)?;
    check_mapping_version(connection, version)?;
    if version < TUPLE_LOCATION_VERSION {
        crate::Catalog::add_document_tuple_location(connection)?;
    }
    if version < TUPLE_COMMAND_VERSION {
        crate::Catalog::add_document_tuple_command(connection)?;
    }
    if version < INDEX_ROOT_VERSION {
        crate::Catalog::add_document_index_root(connection)?;
    }
    if version < 8
        && connection.query_row("SELECT EXISTS(SELECT 1 FROM _uqa_mvcc_runs)", [], |row| {
            row.get::<_, bool>(0)
        })?
    {
        return Err(invalid("predecessor native mapping contains current record runs").into());
    }
    super::sequences::validate_source(connection)?;
    if version < 3 {
        graph_lookup_upgrade::upgrade(connection, identity, version, control)?;
    }
    if version < 4 {
        occurrence_accelerators::create(connection)?;
        for family in [Family::OccurrenceSkips, Family::OccurrenceBlockMax] {
            install_family_guards(connection, family)?;
        }
    }
    if version < 5 {
        connection.execute_batch(super::occurrence_guards::SQL)?;
        install_family_guards(connection, Family::OccurrenceGuards)?;
    }
    if version < 6 {
        connection.execute_batch(super::vector_guards::SQL)?;
        install_family_guards(connection, Family::VectorGuards)?;
        crate::Catalog::upgrade_metadata_cache_triggers(connection)?;
    }
    if version < 8 {
        super::standalone_graph::create(connection)?;
        for &(family, _) in super::standalone_graph::schema::TABLES {
            install_family_guards(connection, family)?;
        }
        for (_, sql) in graph_lookup::source_triggers(&graph_lookup::SCOPED_SOURCES) {
            connection.execute_batch(&sql)?;
        }
    }
    for &(minimum, family, sql) in PROVIDER_TABLES {
        if version < minimum {
            connection.execute_batch(sql)?;
            if family == Family::VectorSums {
                super::vector_sums::backfill(connection, identity, control)?;
            }
            install_family_guards(connection, family)?;
        }
    }
    if version < SEQUENCE_VALUES_VERSION {
        // The backfill writes the history and the materialization itself, before the family's capture triggers exist.
        connection.execute_batch(super::sequence_values::SQL)?;
        super::sequence_values::backfill(connection, identity, control)?;
        install_family_guards(connection, Family::SequenceValues)?;
    }
    if version < FOREIGN_SERVER_METADATA_VERSION {
        connection.execute_batch(super::foreign_servers::SQL)?;
        for action in ["INSERT", "UPDATE", "DELETE"] {
            let (_, sql) = crate::Catalog::cache_revision_trigger(
                Family::ForeignServerMetadata.layout().table,
                false,
                action,
            );
            connection.execute_batch(&sql)?;
        }
        install_family_guards(connection, Family::ForeignServerMetadata)?;
    }
    if version < EQUALITY_INDEX_VERSION {
        install_equality_projection(connection)?;
    } else if version < ORDERED_KEYS_VERSION {
        // The keys of an earlier format are equal for equal values and in no order: every key is written again.
        install_equality_keys(connection)?;
    }
    if version < SIGNED_PATH_IDS_VERSION {
        crate::Catalog::upgrade_path_pair_ids(connection)?;
        install_family_guards(connection, Family::GraphPathPairs)?;
    }
    if version < HEAP_RETIREMENT_VERSION {
        install_heap_revisions(connection)?;
    }
    if version < DOCUMENT_FIELDS_VERSION {
        super::document_fields::schema::upgrade(connection, control)?;
    }
    if version < CURRENT_VERSION {
        upgrade_format(connection, version, identity)?;
    }
    super::standalone_graph::validate_legacy_guards(connection, control)?;
    Ok(NativeMapping {
        identity,
        namespace: namespace(connection)?,
    })
}

fn upgrade_format(
    connection: &Connection,
    version: u32,
    identity: DatabaseId,
) -> PhysicalResult<()> {
    let data_namespace = if version >= RECORD_NAMESPACE_VERSION {
        namespace(connection)?.0
    } else {
        identity
    };
    connection.execute_batch("DROP TABLE _uqa_mvcc_native_format")?;
    connection.execute_batch(&format_definition(CURRENT_VERSION))?;
    insert_format(connection, data_namespace)?;
    for action in ["INSERT", "UPDATE", "DELETE"] {
        connection.execute_batch(&schema::trigger(FORMAT_TABLE, action).1)?;
    }
    validate_format(connection, CURRENT_VERSION)?;
    check_mapping_version(connection, CURRENT_VERSION)
}

fn install_guards(transaction: &Connection) -> PhysicalResult<()> {
    for name in std::iter::once(FORMAT_TABLE).chain(TABLES.map(|(name, _)| name)) {
        for action in ["INSERT", "UPDATE", "DELETE"] {
            transaction.execute_batch(&schema::trigger(name, action).1)?;
        }
    }
    for family in Family::all() {
        install_family_guards(transaction, family)?;
    }
    for (_, sql) in graph_lookup::triggers() {
        transaction.execute_batch(&sql)?;
    }
    Ok(())
}

fn install_family_guards(transaction: &Connection, family: Family) -> PhysicalResult<()> {
    for action in ["INSERT", "UPDATE", "DELETE"] {
        if family != Family::TableOwners {
            transaction.execute_batch(&schema::trigger(family.layout().table, action).1)?;
        }
        transaction.execute_batch(&capture::trigger(family, action).1)?;
    }
    Ok(())
}

fn validate_format(connection: &Connection, version: u32) -> PhysicalResult<()> {
    let legacy = version == 1;
    let format_sql = format_definition(version);
    for (name, sql) in std::iter::once((FORMAT_TABLE, format_sql.as_str())).chain(TABLES) {
        require_definition(connection, name, sql)?;
        for action in ["INSERT", "UPDATE", "DELETE"] {
            let (name, sql) = schema::trigger(name, action);
            require_definition(connection, &name, &sql)?;
        }
    }
    require_definition(connection, "_uqa_mvcc_native_owner_identity", OWNER_INDEX)?;
    if version >= 4 {
        for (family, sql) in occurrence_accelerators::TABLES {
            require_definition(connection, family.layout().table, sql)?;
        }
    }
    if version >= 5 {
        require_definition(
            connection,
            Family::OccurrenceGuards.layout().table,
            super::occurrence_guards::SQL,
        )?;
    }
    if version >= 6 {
        require_definition(
            connection,
            Family::VectorGuards.layout().table,
            super::vector_guards::SQL,
        )?;
    }
    if version >= 8 {
        for &(family, sql) in super::standalone_graph::schema::TABLES {
            require_definition(connection, family.layout().table, sql)?;
        }
        for (name, sql) in graph_lookup::source_triggers(&graph_lookup::SCOPED_SOURCES) {
            require_definition(connection, &name, &sql)?;
        }
    }
    for &(minimum, family, sql) in PROVIDER_TABLES {
        if version >= minimum {
            require_definition(connection, family.layout().table, sql)?;
        }
    }
    if version >= SEQUENCE_VALUES_VERSION {
        require_definition(
            connection,
            Family::SequenceValues.layout().table,
            super::sequence_values::SQL,
        )?;
    }
    if version >= DOCUMENT_FIELDS_VERSION {
        super::document_fields::schema::validate(connection)?;
    }
    validate_foreign_server_metadata(connection, version)?;
    validate_equality_index(connection, version)?;
    if version >= SIGNED_PATH_IDS_VERSION {
        require_definition(
            connection,
            Family::GraphPathPairs.layout().table,
            crate::Catalog::PATH_PAIRS_SQL,
        )?;
    }
    for family in families(version) {
        for action in ["INSERT", "UPDATE", "DELETE"] {
            let (name, sql) = schema::trigger(family.layout().table, action);
            require_definition(connection, &name, &sql)?;
            let (name, sql) = capture::trigger(family, action);
            require_definition(connection, &name, &sql)?;
        }
    }
    validate_cache_triggers(connection, version)?;
    if !legacy {
        require_definition(
            connection,
            Family::GraphLookups.layout().table,
            graph_lookup::SQL,
        )?;
        let sources = if version == 2 {
            &graph_lookup::SOURCES[..3]
        } else {
            &graph_lookup::SOURCES[..]
        };
        for (name, sql) in graph_lookup::source_triggers(sources) {
            require_definition(connection, &name, &sql)?;
        }
    }
    validate_layouts(connection, version)
}

fn install_equality_projection(connection: &Connection) -> PhysicalResult<()> {
    install_equality_keys(connection)?;
    crate::btree_index::coverage::install(connection)?;
    for (name, _) in crate::btree_index::coverage::TABLES {
        for action in ["INSERT", "UPDATE", "DELETE"] {
            connection.execute_batch(&schema::trigger(name, action).1.replacen(
                "CREATE TRIGGER",
                "CREATE TRIGGER IF NOT EXISTS",
                1,
            ))?;
        }
    }
    Ok(())
}

fn install_equality_keys(connection: &Connection) -> PhysicalResult<()> {
    crate::btree_index::equality::install(connection)?;
    for action in ["INSERT", "UPDATE", "DELETE"] {
        let (_, sql) = schema::trigger(crate::btree_index::equality::TABLE_NAME, action);
        connection.execute_batch(&sql.replacen(
            "CREATE TRIGGER",
            "CREATE TRIGGER IF NOT EXISTS",
            1,
        ))?;
    }
    Ok(())
}

fn validate_equality_index(connection: &Connection, version: u32) -> PhysicalResult<()> {
    if version >= EQUALITY_INDEX_VERSION {
        require_definition(
            connection,
            crate::btree_index::equality::INDEX_NAME,
            if version >= STORED_EQUALITY_KEYS_VERSION {
                crate::btree_index::equality::INDEX_SQL
            } else {
                crate::btree_index::equality::LEGACY_INDEX_SQL
            },
        )?;
        if version >= STORED_EQUALITY_KEYS_VERSION {
            require_definition(
                connection,
                crate::btree_index::equality::TABLE_NAME,
                crate::btree_index::equality::TABLE_SQL,
            )?;
            for action in ["INSERT", "UPDATE", "DELETE"] {
                let (name, sql) = schema::trigger(crate::btree_index::equality::TABLE_NAME, action);
                require_definition(connection, &name, &sql)?;
            }
            let triggers = if version >= ORDERED_KEYS_VERSION {
                crate::btree_index::equality::triggers()
            } else {
                crate::btree_index::equality::equal_key_triggers()
            };
            for (name, sql) in triggers {
                require_definition(connection, &name, &sql)?;
            }
        }
        for (name, sql) in crate::btree_index::coverage::TABLES {
            require_definition(connection, name, sql)?;
            for action in ["INSERT", "UPDATE", "DELETE"] {
                let (name, sql) = schema::trigger(name, action);
                require_definition(connection, &name, &sql)?;
            }
        }
        for (name, sql) in crate::btree_index::coverage::triggers() {
            require_definition(connection, &name, &sql)?;
        }
    }
    Ok(())
}

fn validate_foreign_server_metadata(connection: &Connection, version: u32) -> PhysicalResult<()> {
    if version >= FOREIGN_SERVER_METADATA_VERSION {
        require_definition(
            connection,
            Family::ForeignServerMetadata.layout().table,
            super::foreign_servers::SQL,
        )?;
    }
    Ok(())
}

fn require_definition(connection: &Connection, name: &str, sql: &str) -> PhysicalResult<()> {
    if schema::definition_matches(connection, name, sql)? != Some(true) {
        return Err(invalid("missing or changed native materialization schema or guard").into());
    }
    Ok(())
}

fn revision_trigger(family: Family, event: &str, version: u32) -> (String, String) {
    let layout = family.layout();
    if version >= HEAP_RETIREMENT_VERSION && family.heap_projection() {
        crate::Catalog::heap_cache_revision_trigger(layout.table, event)
    } else {
        crate::Catalog::cache_revision_trigger(
            layout.table,
            layout.columns.contains(&"table_name"),
            event,
        )
    }
}

#[cfg(test)]
pub(super) fn previous_heap_revisions(connection: &Connection) -> rusqlite::Result<()> {
    for family in cache_families(CURRENT_VERSION).filter(|family| family.heap_projection()) {
        for event in ["INSERT", "DELETE", "UPDATE"] {
            let (name, sql) = revision_trigger(family, event, INDEX_ROOT_VERSION);
            connection.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}; {sql}"))?;
        }
    }
    Ok(())
}

fn install_heap_revisions(connection: &Connection) -> PhysicalResult<()> {
    for family in cache_families(CURRENT_VERSION).filter(|family| family.heap_projection()) {
        for event in ["INSERT", "DELETE", "UPDATE"] {
            let (name, sql) = revision_trigger(family, event, CURRENT_VERSION);
            require_definition(
                connection,
                &name,
                &revision_trigger(family, event, INDEX_ROOT_VERSION).1,
            )?;
            connection.execute_batch(&format!("DROP TRIGGER {name}; {sql}"))?;
        }
    }
    Ok(())
}

fn validate_cache_triggers(connection: &Connection, version: u32) -> PhysicalResult<()> {
    for family in cache_families(version) {
        for event in ["INSERT", "DELETE", "UPDATE"] {
            let (name, sql) = revision_trigger(family, event, version);
            require_definition(connection, &name, &sql)?;
        }
    }
    Ok(())
}

fn cache_families(version: u32) -> impl Iterator<Item = Family> {
    families(version).filter(|family| {
        !family.is_standalone_graph()
            && !matches!(
                family,
                Family::CacheRevisions
                    | Family::TableOwners
                    | Family::OccurrenceGuards
                    | Family::VectorGuards
                    | Family::GraphLookups
                    | Family::GraphPathPairs
                    | Family::GraphPathIndexState
                    | Family::DiskANNRecords
                    | Family::VectorOrigins
                    | Family::VectorChanges
                    | Family::VectorPopulations
                    | Family::VectorPopulationWitnesses
                    | Family::VectorSums
                    | Family::SequenceValues
                    | Family::TupleMarks
                    | Family::MultiXacts
                    | Family::ModelRecords
                    | Family::RetiredHeaps
            )
    })
}

/// The greatest family present in this image's declared native format.
pub(super) fn image_family_ceiling(version: u32) -> Option<Family> {
    if !(RECORD_IMAGE_VERSION..=CURRENT_VERSION).contains(&version) {
        return None;
    }
    families(version).next_back()
}

fn families(version: u32) -> impl DoubleEndedIterator<Item = Family> {
    Family::all().filter(move |family| match family {
        family if family.is_standalone_graph() => version >= 8,
        Family::GraphLookups => version >= 2,
        Family::OccurrenceSkips | Family::OccurrenceBlockMax => version >= 4,
        Family::OccurrenceGuards => version >= 5,
        Family::VectorGuards => version >= 6,
        Family::SequenceValues => version >= SEQUENCE_VALUES_VERSION,
        Family::ForeignServerMetadata => version >= FOREIGN_SERVER_METADATA_VERSION,
        _ => PROVIDER_TABLES
            .iter()
            .find(|(_, registered, _)| registered == family)
            .is_none_or(|(introduced, _, _)| version >= *introduced),
    })
}

fn document_columns(version: u32) -> usize {
    super::NativeRecordLayout::ORIGINAL_DOCUMENT_COLUMNS
        + usize::from(version >= TUPLE_LOCATION_VERSION)
        + usize::from(version >= TUPLE_COMMAND_VERSION)
        + usize::from(version >= INDEX_ROOT_VERSION)
}

fn validate_layouts(connection: &Connection, version: u32) -> PhysicalResult<()> {
    schema::image_binding::validate(connection)?;
    for family in families(version) {
        let layout = family.layout();
        let width = if family == Family::Documents {
            document_columns(version)
        } else {
            layout.columns.len()
        };
        let mut statement = connection.prepare(&format!("PRAGMA table_info({})", layout.table))?;
        let mut rows = statement.query([])?;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            if count >= width {
                return Err(invalid("unexpected native materialization column").into());
            }
            let name = row
                .get_ref(1)?
                .as_str()
                .map_err(|_| invalid("native column name is not UTF-8"))?;
            let kind = row
                .get_ref(2)?
                .as_str()
                .map_err(|_| invalid("native column type is not UTF-8"))?;
            let not_null: bool = row.get(3)?;
            let primary = usize::from(row.get::<_, u16>(5)?);
            let expected_key = layout
                .primary_key
                .iter()
                .position(|&column| column == count)
                .map_or(0, |slot| slot + 1);
            if name != layout.columns[count]
                || kind != layout.column_types[count].declaration()
                || not_null == layout.nullable[count]
                || primary != expected_key
            {
                return Err(invalid(
                    "native materialization columns do not match the record layout",
                )
                .into());
            }
            count += 1;
        }
        if count != width {
            return Err(invalid("missing native materialization columns").into());
        }
    }
    let mut statement = connection.prepare(
        "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT GLOB 'sqlite_*'",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let name = row
            .get_ref(0)?
            .as_str()
            .map_err(|_| invalid("native table name is not UTF-8"))?;
        if !families(version).any(|family| family.layout().table == name)
            && name != FORMAT_TABLE
            && !TABLES.iter().any(|(table, _)| *table == name)
            && name != super::document_fields::schema::TABLE
            && name != crate::btree_index::equality::TABLE_NAME
            && !crate::btree_index::coverage::TABLES
                .iter()
                .any(|(table, _)| *table == name)
            && !schema::TABLES.iter().any(|(table, _)| *table == name)
            && name != schema::image_binding::IMAGE.0
        {
            return Err(invalid("unmapped native table requires an explicit record family").into());
        }
    }
    Ok(())
}
