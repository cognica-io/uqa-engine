//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind a requested clustering index under the heap lock and retain object identities across per-table transactions.

use super::{
    analyze::{admit_target, AnalyzeContext, AnalyzeTarget, SelectedAnalyzeTarget},
    VacuumContext,
};
use crate::{
    catalog::{index::index_definition, security::table_authorization::TableAuthorizationContext},
    row_locks::RelationLockMode,
    schema::indexes::registry::{binding, lifecycle, IndexPublicationKind, IndexRegistryContext},
    storage_errors::storage_error,
};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{ClusterStmt, IndexKey},
    catalog::{
        access_methods::stored_index_method,
        index::{IndexCatalogIdentity, IndexDefinition},
        security::table::TableACLPrivilege,
    },
    maintenance::MaintenanceCommand,
    SQLError, SQLResult,
};
use uqa_storage::{CatalogIndexRow, StorageBackendError};

pub enum Task {
    Named {
        table: String,
        index: Option<String>,
    },
    Database,
    Selected(Selection),
}

pub struct Selection {
    table: AnalyzeTarget,
    index: [u8; 16],
    require_mark: bool,
}

pub struct Index {
    pub table: String,
    pub relation: RelationIdentity,
    pub keys: Vec<IndexKey>,
    pub definition: IndexDefinition,
}

pub enum Plan {
    Rewrite(Box<Index>),
    Batch(Vec<Selection>),
}

pub fn run(context: &VacuumContext<'_>, statement: &ClusterStmt) -> Result<SQLResult, SQLError> {
    let task = match &statement.relation {
        Some(table) => Task::Named {
            table: table.local_relation_name()?,
            index: statement.index.clone(),
        },
        None => Task::Database,
    };
    let execute = |task| {
        context
            .maintenance
            .cluster_target(task, statement.verbose)
            .map_err(|error| storage_error("CLUSTER", &error))
    };
    for selection in execute(task)? {
        execute(Task::Selected(selection))?;
    }
    Ok(SQLResult::empty())
}

fn failed(error: StorageBackendError) -> SQLError {
    storage_error("clustering index", &error)
}

fn diagnostic(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}

fn address(definition: &IndexDefinition) -> Result<&IndexCatalogIdentity, SQLError> {
    definition
        .catalog
        .as_ref()
        .ok_or_else(|| SQLError::Internal("index has no catalog identity".into()))
}

fn select(
    context: &IndexRegistryContext<'_>,
    table: &RelationIdentity,
    requested: Option<&str>,
) -> Result<CatalogIndexRow, SQLError> {
    let rows = context.publication.index_catalog();
    let name = &table.name;
    let owner = table.qualified_name();
    if let Some(index) = requested {
        let relation = RelationIdentity::new(&table.schema, index);
        let Some(row) = rows.get(&relation) else {
            let catalog = context.identities.catalog.current_catalog_snapshot();
            let resolution = context.identities.session.relation_name_resolution();
            if catalog
                .relation_kind_resolution(&resolution, &relation.qualified_name())?
                .into_found()
                .is_some()
            {
                return Err(diagnostic("42809", format!("\"{index}\" is not an index")));
            }
            return Err(diagnostic(
                "42704",
                format!("index \"{index}\" for table \"{name}\" does not exist"),
            ));
        };
        if row.table_name != owner {
            return Err(diagnostic(
                "42809",
                format!("\"{index}\" is not an index for table \"{name}\""),
            ));
        }
        return Ok(row.clone());
    }
    for row in rows.values().filter(|row| row.table_name == owner) {
        if index_definition(row).map_err(failed)?.clustered {
            return Ok(row.clone());
        }
    }
    Err(diagnostic(
        "42704",
        format!("there is no previously clustered index for table \"{name}\""),
    ))
}

fn validate(row: &CatalogIndexRow, definition: &IndexDefinition) -> Result<(), SQLError> {
    let name = &row.relation.name;
    if !stored_index_method(&row.index_type).is_some_and(|method| method.supports_clustering()) {
        return Err(diagnostic("0A000", format!("cannot cluster on index \"{name}\" because access method does not support clustering")));
    }
    if definition.predicate.is_some() {
        return Err(diagnostic(
            "0A000",
            format!("cannot cluster on partial index \"{name}\""),
        ));
    }
    Ok(())
}

/// ALTER TABLE and a completed heap rewrite use the same transactional index metadata.
pub fn mark(
    context: &IndexRegistryContext<'_>,
    table: &str,
    selected: Option<[u8; 16]>,
) -> Result<(), SQLError> {
    let rows = context.publication.index_catalog();
    let mut candidate = rows.as_ref().clone();
    let mut changed = Vec::new();
    for row in rows.values().filter(|row| row.table_name == table) {
        let mut definition = index_definition(row).map_err(failed)?;
        let clustered = Some(address(&definition)?.identity.object_id) == selected;
        if definition.clustered != clustered {
            definition.clustered = clustered;
            let mut row = row.clone();
            row.definition_json = Some(
                serde_json::to_string(&definition)
                    .map_err(|error| SQLError::Internal(error.to_string()))?,
            );
            candidate.replace(row.clone()).map_err(failed)?;
            changed.push(row);
        }
    }
    if !changed.is_empty() {
        for row in changed {
            context
                .publication
                .persist_index(&row, IndexPublicationKind::Metadata)
                .map_err(failed)?;
        }
        context.publication.publish_indexes(candidate);
    }
    Ok(())
}

pub fn set_cluster_index(
    context: &IndexRegistryContext<'_>,
    table: &str,
    requested: Option<&str>,
) -> Result<(), SQLError> {
    let relation = RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
    let selected = if let Some(name) = requested {
        let row = select(context, &relation, Some(name))?;
        let definition = index_definition(&row).map_err(failed)?;
        validate(&row, &definition)?;
        let id = address(&definition)?.identity.object_id;
        binding::index_identity(context, id, RelationLockMode::AccessExclusive).map_err(failed)?;
        Some(id)
    } else {
        None
    };
    if context
        .hierarchy
        .table_hierarchy(table)?
        .partition_spec
        .is_some()
    {
        return Err(diagnostic(
            "0A000",
            "cannot mark index clustered in partitioned table",
        ));
    }
    mark(context, table, selected)
}

fn batch(
    analyze: &AnalyzeContext<'_>,
    rows: impl IntoIterator<Item = CatalogIndexRow>,
    require_mark: bool,
    in_block: bool,
) -> Result<Plan, SQLError> {
    if in_block {
        return Err(diagnostic(
            "25001",
            "CLUSTER cannot run inside a transaction block",
        ));
    }
    let mut selections = Vec::new();
    for row in rows {
        let definition = index_definition(&row).map_err(failed)?;
        if require_mark && !definition.clustered {
            continue;
        }
        let identity = address(&definition)?;
        if let Some(table) = analyze
            .catalog
            .current_target(identity.table_object_id)
            .filter(|table| !table.partitioned)
        {
            selections.push(Selection {
                table,
                index: identity.identity.object_id,
                require_mark,
            });
        }
    }
    Ok(Plan::Batch(selections))
}

pub fn prepare(
    context: &IndexRegistryContext<'_>,
    analyze: &AnalyzeContext<'_>,
    authorization: &TableAuthorizationContext<'_>,
    task: Task,
    in_block: bool,
) -> Result<Plan, SQLError> {
    let mode = RelationLockMode::AccessExclusive;
    let (id, require_mark, table) = match task {
        Task::Database => {
            let rows = context.publication.index_catalog();
            return batch(analyze, rows.values().cloned(), true, in_block);
        }
        Task::Named { table, index } => {
            let relation = binding::table(context, &table, mode).map_err(failed)?;
            let name = relation.qualified_name();
            authorization.ensure_table_privilege(&name, TableACLPrivilege::Maintain)?;
            let row = select(context, &relation, index.as_deref())?;
            if context
                .hierarchy
                .table_hierarchy(&name)?
                .partition_spec
                .is_some()
            {
                let rows = context.publication.index_catalog();
                let children =
                    lifecycle::descendants(rows.as_ref(), &row.relation).map_err(failed)?;
                return batch(analyze, children, false, in_block);
            }
            let definition = index_definition(&row).map_err(failed)?;
            (address(&definition)?.identity.object_id, false, name)
        }
        Task::Selected(selection) => {
            let Some(table) = admit_target(
                analyze,
                SelectedAnalyzeTarget::Discovered(selection.table),
                MaintenanceCommand::Cluster,
                mode,
            )?
            else {
                return Ok(Plan::Batch(Vec::new()));
            };
            (selection.index, selection.require_mark, table.name)
        }
    };
    let Some(row) = binding::index_identity(context, id, mode).map_err(failed)? else {
        return Ok(Plan::Batch(Vec::new()));
    };
    let definition = index_definition(&row).map_err(failed)?;
    if row.table_name != table || (require_mark && !definition.clustered) {
        return Ok(Plan::Batch(Vec::new()));
    }
    validate(&row, &definition)?;
    Ok(Plan::Rewrite(Box::new(Index {
        table,
        relation: row.relation,
        keys: IndexKey::read_stored_uncontrolled(&row.columns_json)?,
        definition,
    })))
}

impl Index {
    pub fn scan_notice(&self) -> uqa_sql::SQLNotice {
        uqa_sql::SQLNotice::new(
            uqa_sql::NoticeLevel::Info,
            format!(
                "clustering \"{}\" using sequential scan and sort",
                self.table
            ),
        )
    }

    pub fn mark(&self, context: &IndexRegistryContext<'_>) -> Result<(), SQLError> {
        mark(
            context,
            &self.table,
            Some(address(&self.definition)?.identity.object_id),
        )
    }
}
