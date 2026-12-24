//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Storage-owned, rollback-safe cache generations for every catalog session.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::{quote_sql_identifier, Catalog, OptionalExtension, Result, SQLiteError};
use crate::mvcc::native::NativeSnapshot;
use crate::mvcc::native::VECTOR_FIELD_GUARD_PREFIX;
use uqa_storage::catalog::graph_guards::METADATA_PREFIX as GRAPH_GUARD_PREFIX;
use uqa_storage::{mvcc::HeapRetirementKeys, CatalogCacheRevisions};

/// Both document and B-tree entry triggers advance this scope for the affected table.
pub(crate) const TABLE_DATA_SCOPE: &str = "data";

const METADATA_SCOPES: [(&str, &str); 4] = [
    ("uqa.statistics.maintenance.v1:", "maintenance"),
    ("uqa.statistics.extensions.v1:", "statistics"),
    ("uqa.table_next_id.v1:", TABLE_DATA_SCOPE),
    ("graph_label_registry::", "graph"),
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MetadataTriggerFormat {
    TextNames,
    BinaryNames,
    AllocationGuards,
    GraphLifetimes,
    RelationACLTuples,
    VectorFieldGuards,
    StatisticsExtensions,
    HeapRetirements,
}

pub(super) fn metadata_scope(name: &str) -> Option<(&'static str, &str)> {
    if name.starts_with(uqa_storage::catalog::relation_acl::METADATA_PREFIX) {
        return Some(("catalog", ""));
    }
    if matches!(
        name,
        "graph_identifier_generation" | "graph_identifier_data_revision"
    ) || name.starts_with("graph_definition_data_revision::")
        || name.starts_with(GRAPH_GUARD_PREFIX)
        || name.starts_with(VECTOR_FIELD_GUARD_PREFIX)
        || name.starts_with(HeapRetirementKeys::METADATA_PREFIX)
    {
        return None;
    }
    for (prefix, kind) in METADATA_SCOPES {
        if let Some(name) = name.strip_prefix(prefix) {
            return Some((kind, name));
        }
    }
    Some(("registry", ""))
}

impl Catalog {
    pub(super) fn install_cache_revision_tracking(conn: &rusqlite::Connection) -> Result<()> {
        let tables = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND substr(name, 1, 1) = '_' AND name NOT GLOB '_uqa_mvcc_*' AND name NOT IN ('_cache_revisions', '_graph_path_pairs', '_graph_path_index_state', '_btree_document_population', '_btree_index_population') ORDER BY name")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for table in tables {
            let columns = Self::table_columns(conn, &table)?.unwrap_or_default();
            for event in ["INSERT", "DELETE", "UPDATE"] {
                let (_, sql) =
                    Self::cache_revision_trigger(&table, columns.contains_key("table_name"), event);
                conn.execute_batch(&sql.replacen(
                    "CREATE TRIGGER",
                    "CREATE TRIGGER IF NOT EXISTS",
                    1,
                ))?;
            }
        }
        Ok(())
    }

    pub(crate) fn cache_revision_trigger(
        table: &str,
        has_table_name: bool,
        event: &str,
    ) -> (String, String) {
        cache_trigger(
            table,
            has_table_name,
            event,
            MetadataTriggerFormat::HeapRetirements,
            false,
        )
    }

    pub(crate) fn heap_cache_revision_trigger(table: &str, event: &str) -> (String, String) {
        cache_trigger(
            table,
            true,
            event,
            MetadataTriggerFormat::HeapRetirements,
            true,
        )
    }

    /// Upgrade known metadata trigger encodings and exclude internal allocation state without altering data or revision history. The caller owns the schema transaction.
    pub(crate) fn upgrade_metadata_cache_triggers(conn: &rusqlite::Connection) -> Result<()> {
        const UPGRADEABLE_FORMATS: [MetadataTriggerFormat; 7] = [
            MetadataTriggerFormat::TextNames,
            MetadataTriggerFormat::BinaryNames,
            MetadataTriggerFormat::AllocationGuards,
            MetadataTriggerFormat::GraphLifetimes,
            MetadataTriggerFormat::RelationACLTuples,
            MetadataTriggerFormat::VectorFieldGuards,
            MetadataTriggerFormat::StatisticsExtensions,
        ];
        for event in ["INSERT", "DELETE", "UPDATE"] {
            let (name, expected) = Self::cache_revision_trigger("_metadata", false, event);
            let current: Option<String> = conn
                .query_row(
                    "SELECT sql FROM sqlite_schema WHERE type = 'trigger' AND name = ?1",
                    [&name],
                    |row| row.get(0),
                )
                .optional()?;
            if current.as_deref() == Some(expected.as_str()) {
                continue;
            }
            let matches_known_previous = UPGRADEABLE_FORMATS.iter().any(|&format| {
                let candidate = cache_trigger("_metadata", false, event, format, false).1;
                current.as_deref() == Some(candidate.as_str())
            });
            if !matches_known_previous {
                return Err(SQLiteError::StorageBackend(
                    "missing or changed metadata cache trigger".into(),
                ));
            }
            conn.execute_batch(&format!(
                "DROP TRIGGER {}; {expected}",
                quote_sql_identifier(&name)
            ))?;
        }
        Ok(())
    }

    pub fn cache_revisions(&self) -> Result<CatalogCacheRevisions> {
        if let Some(revisions) = self.read_native(NativeSnapshot::cache_revisions)? {
            return Ok(revisions);
        }
        self.conn.with(|conn| {
            let mut revisions = CatalogCacheRevisions {
                graphs: Some(BTreeMap::new()),
                storage_schema: u64::from(conn.pragma_query_value(
                    None,
                    "schema_version",
                    |row| row.get::<_, u32>(0),
                )?),
                ..CatalogCacheRevisions::default()
            };
            let mut statement = conn.prepare_cached(
                "SELECT kind, name, generation FROM _cache_revisions ORDER BY kind, name",
            )?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let kind: String = row.get(0)?;
                let name: String = row.get(1)?;
                let generation = u64::try_from(row.get::<_, i64>(2)?)
                    .map_err(|_| SQLiteError::StorageBackend("negative cache revision".into()))?;
                *revision_slot(&mut revisions, &kind, &name)? = generation;
            }
            Ok(revisions)
        })
    }
}

pub(super) fn revision_slot<'a>(
    revisions: &'a mut CatalogCacheRevisions,
    kind: &str,
    name: &str,
) -> Result<&'a mut u64> {
    Ok(match kind {
        "catalog" => &mut revisions.table_catalog,
        "registry" => &mut revisions.registries,
        "graph" => revisions
            .graphs
            .as_mut()
            .expect("graph tracking enabled")
            .entry(name.into())
            .or_default(),
        TABLE_DATA_SCOPE => revisions.table_data.entry(name.into()).or_default(),
        "statistics" => revisions.column_statistics.entry(name.into()).or_default(),
        "maintenance" => revisions
            .statistics_maintenance
            .entry(name.into())
            .or_default(),
        _ => {
            return Err(SQLiteError::StorageBackend(format!(
                "unknown cache revision kind `{kind}`"
            )))
        }
    })
}

fn cache_trigger(
    table: &str,
    has_table_name: bool,
    event: &str,
    encoding: MetadataTriggerFormat,
    heap: bool,
) -> (String, String) {
    let name = format!("uqa_cache_{table}_{event}");
    let images: &[&str] = match event {
        "INSERT" => &["NEW"],
        "DELETE" => &["OLD"],
        _ => &["OLD", "NEW"],
    };
    let mut body = String::new();
    for image in images {
        if matches!(table, "_graph_vertices" | "_graph_edges") {
            let (entity_type, id) = if table == "_graph_vertices" {
                ("vertex", "vertex_id")
            } else {
                ("edge", "edge_id")
            };
            write!(
                body,
                "INSERT INTO _cache_revisions(kind, name, generation) \
                         SELECT 'graph', graph_name, 1 FROM _graph_membership \
                         WHERE entity_type = '{entity_type}' AND entity_id = {image}.{id} \
                         ON CONFLICT(kind, name) DO UPDATE SET generation = generation + 1;"
            )
            .expect("write graph revision trigger");
        } else {
            let (kind, name) = revision_scope(table, has_table_name, image, encoding, heap);
            let mut values = if table == "_metadata"
                && encoding >= MetadataTriggerFormat::AllocationGuards
            {
                let prefix = "graph_definition_data_revision::";
                format!("SELECT {kind}, {name}, 1 WHERE {image}.key NOT IN ('graph_identifier_generation', 'graph_identifier_data_revision') AND substr(CAST({image}.key AS BLOB), 1, {}) != CAST('{prefix}' AS BLOB)", prefix.len())
            } else {
                format!("VALUES ({kind}, {name}, 1)")
            };
            if table == "_metadata" && encoding >= MetadataTriggerFormat::GraphLifetimes {
                write!(values, " AND substr(CAST({image}.key AS BLOB), 1, {}) != CAST('{GRAPH_GUARD_PREFIX}' AS BLOB)", GRAPH_GUARD_PREFIX.len()).expect("write graph guard exclusion");
            }
            if table == "_metadata" && encoding >= MetadataTriggerFormat::VectorFieldGuards {
                write!(values, " AND substr(CAST({image}.key AS BLOB), 1, {}) != CAST('{VECTOR_FIELD_GUARD_PREFIX}' AS BLOB)", VECTOR_FIELD_GUARD_PREFIX.len()).expect("write vector field guard exclusion");
            }
            if table == "_metadata" && encoding >= MetadataTriggerFormat::HeapRetirements {
                let prefix = HeapRetirementKeys::METADATA_PREFIX;
                write!(
                    values,
                    " AND substr(CAST({image}.key AS BLOB), 1, {}) != CAST('{prefix}' AS BLOB)",
                    prefix.len()
                )
                .expect("write heap retirement exclusion");
            }
            write!(
                body,
                "INSERT INTO _cache_revisions(kind, name, generation) {values} \
                         ON CONFLICT(kind, name) DO UPDATE SET generation = generation + 1;"
            )
            .expect("write catalog revision trigger");
        }
    }
    let condition = if heap && event == "DELETE" {
        " WHEN __uqa_mvcc_retiring_heap() = 0"
    } else {
        ""
    };
    let sql = format!(
        "CREATE TRIGGER {} AFTER {event} ON {}{condition} BEGIN {body} END",
        quote_sql_identifier(&name),
        quote_sql_identifier(table)
    );
    (name, sql)
}

fn revision_scope(
    table: &str,
    has_table_name: bool,
    image: &str,
    encoding: MetadataTriggerFormat,
    heap: bool,
) -> (String, String) {
    let binary_names = encoding >= MetadataTriggerFormat::BinaryNames;
    let relation_acls = encoding >= MetadataTriggerFormat::RelationACLTuples;
    let statistics_extensions = encoding >= MetadataTriggerFormat::StatisticsExtensions;
    match table {
        "_tables" => ("'catalog'".into(), "''".into()),
        "_column_stats" => ("'statistics'".into(), format!("{image}.table_name")),
        "_named_graphs" => ("'graph'".into(), format!("{image}.name")),
        "_graph_membership" => ("'graph'".into(), format!("{image}.graph_name")),
        "_metadata" => {
            let key = format!("{image}.key");
            let acl_scope = if relation_acls {
                let prefix = uqa_storage::catalog::relation_acl::METADATA_PREFIX;
                format!(
                    "WHEN substr({key}, 1, {}) = '{prefix}' THEN 'catalog' ",
                    prefix.len()
                )
            } else {
                String::new()
            };
            let [(maintenance, _), (extensions, _), (next_id, _), (graph_labels, _)] =
                METADATA_SCOPES;
            let suffix = |length: usize| {
                if binary_names {
                    format!("CAST(substr(CAST({key} AS BLOB), {}) AS TEXT)", length + 1)
                } else {
                    format!("substr({key}, {})", length + 1)
                }
            };
            let ext_kind = if statistics_extensions {
                format!(
                    "WHEN substr({key}, 1, {}) = '{extensions}' THEN 'statistics' ",
                    extensions.len()
                )
            } else {
                String::new()
            };
            let ext_name = if statistics_extensions {
                format!(
                    "WHEN substr({key}, 1, {}) = '{extensions}' THEN {} ",
                    extensions.len(),
                    suffix(extensions.len())
                )
            } else {
                String::new()
            };
            (
                format!("CASE {acl_scope}WHEN substr({key}, 1, {}) = '{maintenance}' THEN 'maintenance' {ext_kind}WHEN substr({key}, 1, {}) = '{next_id}' THEN '{TABLE_DATA_SCOPE}' WHEN substr({key}, 1, {}) = '{graph_labels}' THEN 'graph' ELSE 'registry' END", maintenance.len(), next_id.len(), graph_labels.len()),
                format!("CASE WHEN substr({key}, 1, {}) = '{maintenance}' THEN {} {ext_name}WHEN substr({key}, 1, {}) = '{next_id}' THEN {} WHEN substr({key}, 1, {}) = '{graph_labels}' THEN {} ELSE '' END", maintenance.len(), suffix(maintenance.len()), next_id.len(), suffix(next_id.len()), graph_labels.len(), suffix(graph_labels.len())),
            )
        }
        // These rows define access paths, not the data stored in those paths.
        "_table_field_analyzers" | "_catalog_indexes" | "_btree_indexes" => {
            ("'registry'".into(), "''".into())
        }
        _ if has_table_name => (
            format!("'{TABLE_DATA_SCOPE}'"),
            if heap {
                // Heap addresses append their generation after the SQL name. Keep
                // cache keys in the same logical namespace as their MVCC records.
                let name = format!("{image}.table_name");
                let boundary = format!("instr(CAST({name} AS BLOB), x'00')");
                format!("CASE WHEN {boundary} > 0 THEN CAST(substr(CAST({name} AS BLOB), 1, {boundary} - 1) AS TEXT) ELSE {name} END")
            } else {
                format!("{image}.table_name")
            },
        ),
        _ => ("'registry'".into(), "''".into()),
    }
}
