//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select indexes under their heap locks. Multi-relation operations retain stable addresses between transactions.

mod verbose;
pub use verbose::ConcurrentReport;

use super::{
    analyze::{self, AnalyzeContext, AnalyzeTarget},
    VacuumContext,
};
use crate::{
    catalog::index::index_definition,
    row_locks::RelationLockMode,
    schema::indexes::{
        binding::bind_index_for_build,
        registry::{binding, lifecycle, IndexRegistryContext},
    },
    storage_errors::storage_error,
};
use uqa_core::{catalog_role::PredefinedRole, RelationIdentity};
use uqa_sql::{
    ast::{CatalogObjectName, IndexBuildMode, ReindexStmt, ReindexTarget},
    catalog::{
        index::IndexCatalogIdentity, resolution::RelationKind, security::table::TableACLPrivilege,
        DATABASE_NAME,
    },
    maintenance::MaintenanceCommand,
    SQLError, SQLNotice, SQLResult,
};
use uqa_storage::{CatalogIndexRow, StorageBackendError};

pub struct Selection {
    table: AnalyzeTarget,
    index: Option<[u8; 16]>,
}

pub enum Plan {
    Batch(Vec<Selection>),
    Rebuild {
        rows: Vec<CatalogIndexRow>,
        mode: IndexBuildMode,
    },
}

pub fn run(context: &VacuumContext<'_>, statement: &ReindexStmt) -> Result<SQLResult, SQLError> {
    let execute = |selected| {
        context
            .maintenance
            .reindex_target(statement, selected)
            .map_err(failed)
    };
    for selected in execute(None)? {
        execute(Some(selected))?;
    }
    Ok(SQLResult::empty())
}

fn failed(error: StorageBackendError) -> SQLError {
    storage_error("REINDEX", &error)
}
fn error(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}
fn check_transaction(in_block: bool, kind: &str) -> Result<(), SQLError> {
    if in_block {
        return Err(error(
            "25001",
            format!("REINDEX {kind} cannot run inside a transaction block"),
        ));
    }
    Ok(())
}
pub(crate) fn address(row: &CatalogIndexRow) -> Result<IndexCatalogIdentity, SQLError> {
    index_definition(row)
        .map_err(failed)?
        .catalog
        .ok_or_else(|| SQLError::Internal("index has no catalog identity".into()))
}

fn require_relation(
    context: &IndexRegistryContext<'_>,
    name: &CatalogObjectName,
    expected: RelationKind,
) -> Result<RelationIdentity, SQLError> {
    let catalog = context.identities.catalog.current_catalog_snapshot();
    let resolution = context.identities.session.relation_name_resolution();
    let requested = name.local_relation_name()?;
    let (canonical, kind) = catalog
        .relation_kind_resolution(&resolution, &requested)?
        .require(&requested)?;
    match (expected, kind) {
        (RelationKind::Index, RelationKind::Index)
        | (RelationKind::Table, RelationKind::Table | RelationKind::MaterializedView) => {}
        (RelationKind::Index, _) => {
            return Err(error("42809", format!("\"{}\" is not an index", name.name)))
        }
        _ => {
            return Err(error(
                "42809",
                format!("\"{}\" is not a table or materialized view", name.name),
            ))
        }
    }
    RelationIdentity::from_legacy_name(&canonical).map_err(SQLError::Internal)
}

fn check_table(
    context: &IndexRegistryContext<'_>,
    table: &str,
    index: Option<&RelationIdentity>,
) -> Result<(), SQLError> {
    let catalog = context.identities.catalog.current_catalog_snapshot();
    let resolution = context.identities.session.relation_name_resolution();
    let table = RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
    let state = catalog
        .snapshot()
        .tables
        .get(&table)
        .ok_or_else(|| SQLError::UnknownTable(table.qualified_name()))?;
    if !catalog.table_has_privilege_to(
        state,
        resolution.current_user(),
        TableACLPrivilege::Maintain,
    ) {
        let (kind, name) = match index {
            Some(index) => ("index", &index.name),
            None => ("table", &table.name),
        };
        return Err(error(
            "42501",
            format!("permission denied for {kind} {name}"),
        ));
    }
    Ok(())
}

fn index_lock(mode: RelationLockMode) -> RelationLockMode {
    if mode == RelationLockMode::ShareUpdateExclusive {
        mode
    } else {
        RelationLockMode::AccessExclusive
    }
}

fn build_mode(
    context: &IndexRegistryContext<'_>,
    table: &str,
    mode: RelationLockMode,
) -> Result<IndexBuildMode, SQLError> {
    if mode != RelationLockMode::ShareUpdateExclusive {
        return Ok(IndexBuildMode::Ordinary);
    }
    let persistence = context
        .publication
        .index_table_persistence(table)
        .map_err(failed)?;
    Ok(IndexBuildMode::Concurrent.for_table(persistence))
}

fn exclusion(
    context: &IndexRegistryContext<'_>,
    row: &CatalogIndexRow,
    definition: &crate::catalog::index::IndexDefinition,
) -> Result<bool, SQLError> {
    if definition.relationships.owning_constraint.is_none() {
        return Ok(false);
    }
    let catalog = context.identities.catalog.current_catalog_snapshot();
    let relation =
        RelationIdentity::from_legacy_name(&row.table_name).map_err(SQLError::Internal)?;
    let table = catalog
        .snapshot()
        .tables
        .get(&relation)
        .ok_or_else(|| SQLError::UnknownTable(row.table_name.clone()))?;
    Ok(crate::catalog::index::owning_key(table, row, definition)?
        .is_some_and(|key| key.without_overlaps))
}

fn rebuild_named_index(
    context: &IndexRegistryContext<'_>,
    row: CatalogIndexRow,
    mode: RelationLockMode,
) -> Result<Plan, SQLError> {
    let mode = build_mode(context, &row.table_name, mode)?;
    if mode.concurrent() && exclusion(context, &row, &index_definition(&row).map_err(failed)?)? {
        return Err(error(
            "0A000",
            "concurrent index creation for exclusion constraints is not supported",
        ));
    }
    Ok(Plan::Rebuild {
        mode,
        rows: vec![row],
    })
}

fn named_index(
    context: &IndexRegistryContext<'_>,
    analyze: &AnalyzeContext<'_>,
    name: &CatalogObjectName,
    mode: RelationLockMode,
    in_block: bool,
) -> Result<Plan, SQLError> {
    let row = bind_index_for_build(
        context.locks,
        mode,
        index_lock(mode),
        || {
            let index = require_relation(context, name, RelationKind::Index)?;
            let catalog = context.publication.index_catalog();
            Ok(catalog.get(&index).cloned())
        },
        |row| check_table(context, &row.table_name, Some(&row.relation)),
    )?
    .ok_or_else(|| SQLError::UnknownTable(name.name.clone()))?;
    if context
        .hierarchy
        .table_hierarchy(&row.table_name)?
        .partition_spec
        .is_none()
    {
        return rebuild_named_index(context, row, mode);
    }
    check_transaction(in_block, "INDEX")?;
    let catalog = context.publication.index_catalog();
    let mut selections = Vec::new();
    for child in lifecycle::descendants(catalog.as_ref(), &row.relation).map_err(failed)? {
        let identity = address(&child)?;
        if let Some(table) = analyze
            .catalog
            .current_target(identity.table_object_id)
            .filter(|t| !t.partitioned)
        {
            selections.push(Selection {
                table,
                index: Some(identity.identity.object_id),
            });
        }
    }
    Ok(Plan::Batch(selections))
}

fn table_indexes(
    context: &IndexRegistryContext<'_>,
    analyze: &AnalyzeContext<'_>,
    table: &str,
    mode: RelationLockMode,
    named: bool,
) -> Result<Plan, SQLError> {
    let build = build_mode(context, table, mode)?;
    let rows = context.publication.index_catalog();
    let mut indexes = rows
        .values()
        .filter(|row| row.table_name == table)
        .map(|row| Ok(address(row)?.identity))
        .collect::<Result<Vec<_>, SQLError>>()?;
    indexes.sort_unstable_by_key(|id| id.oid);
    let mut locked = Vec::new();
    let mut skipped_exclusion = false;
    for identity in indexes {
        if let Some(row) = binding::index_identity(context, identity.object_id, index_lock(mode))
            .map_err(failed)?
        {
            let definition = index_definition(&row).map_err(failed)?;
            let state = &definition.state;
            // A retired relation is no longer part of the heap's index list.
            if !state.live() {
                continue;
            }
            if build.concurrent() && !state.valid() {
                analyze.notices.notice(
                    SQLNotice::warning(format!(
                        r#"skipping reindex of invalid index "{}.{}""#,
                        row.relation.schema, row.relation.name
                    ))
                    .with_sqlstate("55000")
                    .with_hint("Use DROP INDEX or REINDEX INDEX."),
                );
            } else if build.concurrent() && exclusion(context, &row, &definition)? {
                skipped_exclusion = true;
                analyze.notices.notice(SQLNotice::warning(format!(
                    r#"cannot reindex exclusion constraint index "{}.{}" concurrently, skipping"#,
                    row.relation.schema, row.relation.name
                )).with_sqlstate("0A000"));
            } else {
                locked.push(row);
            }
        }
    }
    if named && locked.is_empty() && !skipped_exclusion {
        let local = RelationIdentity::from_legacy_name(table)
            .map_err(SQLError::Internal)?
            .name;
        let reason = if build.concurrent() {
            "that can be reindexed concurrently"
        } else {
            "to reindex"
        };
        analyze.notices.notice(SQLNotice::notice(format!(
            "table \"{local}\" has no indexes {reason}"
        )));
    }
    Ok(Plan::Rebuild {
        rows: locked,
        mode: build,
    })
}

fn tables(tables: Vec<AnalyzeTarget>) -> Plan {
    Plan::Batch(
        tables
            .into_iter()
            .filter(|t| !t.partitioned)
            .map(|table| Selection { table, index: None })
            .collect(),
    )
}

fn batch(
    context: &IndexRegistryContext<'_>,
    analyze: &AnalyzeContext<'_>,
    command: &ReindexStmt,
    in_block: bool,
) -> Result<Plan, SQLError> {
    let catalog = context.identities.catalog.current_catalog_snapshot();
    let resolution = context.identities.session.relation_name_resolution();
    let current = resolution.current_user();
    let can_maintain = catalog.role_is_enabled_for(current, &PredefinedRole::MAINTAIN);
    match &command.target {
        ReindexTarget::Schema(name) => {
            check_transaction(in_block, "SCHEMA")?;
            let schema = catalog
                .schema_security_names(name)?
                .ok_or_else(|| error("3F000", format!("schema \"{name}\" does not exist")))?;
            if !can_maintain && !catalog.role_is_enabled_for(current, &schema.role_owner) {
                return Err(error("42501", format!("must be owner of schema {name}")));
            }
            let mut targets = Vec::new();
            for table in analyze.catalog.all_tables() {
                let id =
                    RelationIdentity::from_legacy_name(&table.name).map_err(SQLError::Internal)?;
                if id.schema == *name {
                    targets.push(table);
                }
            }
            Ok(tables(targets))
        }
        ReindexTarget::System { name } | ReindexTarget::Database { name } => {
            let system = matches!(command.target, ReindexTarget::System { .. });
            check_transaction(in_block, if system { "SYSTEM" } else { "DATABASE" })?;
            if name.as_ref().is_some_and(|name| name != DATABASE_NAME) {
                return Err(error(
                    "0A000",
                    "can only reindex the currently open database",
                ));
            }
            if !can_maintain
                && !catalog
                    .role_is_enabled_for(current, &catalog.database_security_names()?.role_owner)
            {
                return Err(error(
                    "42501",
                    format!("must be owner of database {DATABASE_NAME}"),
                ));
            }
            if system && command.mode.concurrent() {
                return Err(error(
                    "0A000",
                    "cannot reindex system catalogs concurrently",
                ));
            }
            // System indexes are projections of catalog declarations. Only local heap relations own stored keys.
            Ok(tables(if system {
                Vec::new()
            } else {
                analyze.catalog.all_tables()
            }))
        }
        _ => unreachable!("single relations are bound individually"),
    }
}

pub fn prepare(
    context: &IndexRegistryContext<'_>,
    analyze: &AnalyzeContext<'_>,
    command: &ReindexStmt,
    selected: Option<Selection>,
    in_block: bool,
) -> Result<Plan, SQLError> {
    if command.mode.concurrent() {
        check_transaction(in_block, "CONCURRENTLY")?;
    }
    let tablespace = command
        .tablespace
        .as_deref()
        .map(uqa_sql::catalog::tablespaces::Tablespace::require)
        .transpose()?;
    if let Some(destination) = tablespace {
        destination.authorize_creation(|space| {
            let current = context.identities.session.relation_name_resolution();
            context
                .identities
                .catalog
                .current_catalog_snapshot()
                .role_is_enabled_for(current.current_user(), &space.owner)
        })?;
    }
    let plan = select(context, analyze, command, selected, in_block)?;
    if let (Some(space), Plan::Rebuild { rows, .. }) = (tablespace, &plan) {
        if !rows.is_empty() {
            // The bootstrap catalog has one tablespace for local storage. Its pg_class
            // representation is the implicit database default for both replacement paths.
            space.validate_local_storage()?;
        }
    }
    Ok(plan)
}

fn select(
    context: &IndexRegistryContext<'_>,
    analyze: &AnalyzeContext<'_>,
    command: &ReindexStmt,
    selected: Option<Selection>,
    in_block: bool,
) -> Result<Plan, SQLError> {
    let mode = if command.mode.concurrent() {
        RelationLockMode::ShareUpdateExclusive
    } else {
        RelationLockMode::Share
    };
    if let Some(selection) = selected {
        let Some(table) = analyze::lock_identity(
            analyze,
            &selection.table,
            mode,
            MaintenanceCommand::Reindex.into(),
            false,
        )?
        else {
            return Ok(Plan::Batch(Vec::new()));
        };
        if let Some(id) = selection.index {
            let row = binding::index_identity(context, id, index_lock(mode)).map_err(failed)?;
            return match row.filter(|row| row.table_name == table.name) {
                Some(row) => rebuild_named_index(context, row, mode),
                None => Ok(Plan::Batch(Vec::new())),
            };
        }
        return table_indexes(context, analyze, &table.name, mode, false);
    }
    match &command.target {
        ReindexTarget::Index(name) => named_index(context, analyze, name, mode, in_block),
        ReindexTarget::Table(name) => {
            let table = require_relation(context, name, RelationKind::Table)?;
            let table = binding::table(context, &table.qualified_name(), mode)
                .map_err(failed)?
                .qualified_name();
            check_table(context, &table, None)?;
            if context
                .hierarchy
                .table_hierarchy(&table)?
                .partition_spec
                .is_some()
            {
                check_transaction(in_block, "TABLE")?;
                return Ok(tables(analyze.catalog.descendants(&table)?));
            }
            table_indexes(context, analyze, &table, mode, true)
        }
        _ => batch(context, analyze, command, in_block),
    }
}

pub fn rebuild(
    registry: &IndexRegistryContext<'_>,
    creation: &crate::schema::indexes::creation::IndexCreationContext<'_>,
    rows: &[CatalogIndexRow],
    command: &ReindexStmt,
) -> uqa_storage::StorageBackendResult<()> {
    use crate::schema::indexes::{creation::IndexBuildCommand, registry::builds};
    use uqa_sql::catalog::backend_progress::create_index::Command;
    let failure = |error| crate::storage_errors::catalog_read_error("REINDEX", error);
    for row in rows {
        let usage = command.verbose.then(verbose::Usage::start);
        let _owner = creation
            .publication
            .index_owner_scope(&row.table_name)
            .map_err(failure)?;
        let binding = address(row).map_err(failure)?;
        if let Some(build) = builds::PreparedBuild::select(row)? {
            let progress = creation
                .publication
                .begin_index_build(
                    &row.table_name,
                    build.builder,
                    Command::Reindex,
                    Some(binding.identity.oid),
                )
                .map_err(failure)?;
            let work = IndexBuildCommand {
                statement: &build.statement,
                builder: build.builder,
                keys: &creation.unique,
                progress: progress.as_deref(),
            };
            build.run(registry, work.progress)?;
            registry.publication.rebuild_index(row, &binding, work)?;
        }
        if let Some(usage) = usage {
            creation
                .notices
                .push(usage.finish(verbose::index_notice(&row.relation.name), false));
        }
    }
    replace_storage(registry, rows, true)
}

/// Each physical replacement consumes a fresh relation file number from the transaction's OID allocator. Logical addresses, constraint links and stored key identities do not move.
fn replace_storage(
    registry: &IndexRegistryContext<'_>,
    rows: &[CatalogIndexRow],
    revalidated: bool,
) -> uqa_storage::StorageBackendResult<()> {
    use crate::schema::indexes::references::PreparedIndexMetadata;
    use uqa_sql::schema::constraint_metadata::CatalogOidClass;
    let mut allocator = registry
        .identities
        .allocator(crate::catalog::identity::allocate_catalog_object_id);
    let mut changed = Vec::with_capacity(rows.len());
    for row in rows {
        let next = allocator
            .allocate_catalog_oid_matching(CatalogOidClass::Relation, |_| true)
            .map_err(|error| {
                crate::storage_errors::catalog_read_error("reserve index storage", error)
            })?;
        let file = u32::try_from(next)
            .ok()
            .and_then(std::num::NonZeroU32::new)
            .ok_or_else(|| StorageBackendError::Other("invalid index file number".into()))?;
        let mut definition = index_definition(row)?;
        definition.file_node = Some(file);
        if revalidated {
            definition.state = uqa_sql::catalog::index::IndexState::Valid;
        }
        let mut replacement = row.clone();
        replacement.definition_json = Some(serde_json::to_string(&definition)?);
        changed.push(replacement);
    }
    let current = registry.publication.index_catalog();
    PreparedIndexMetadata::from_updates(current.as_ref(), changed)?.publish(registry.publication)
}

/// A heap rewrite or truncation replaces each local index along with the table.
pub fn replace_table_storage(
    context: &IndexRegistryContext<'_>,
    table: &str,
) -> uqa_storage::StorageBackendResult<()> {
    let catalog = context.publication.index_catalog();
    let rows = catalog
        .values()
        .filter(|row| row.table_name == table)
        .cloned()
        .collect::<Vec<_>>();
    replace_storage(context, &rows, false)
}
