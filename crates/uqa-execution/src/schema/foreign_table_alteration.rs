//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Foreign-table ALTER execution and publication through retained catalog write guards.
use super::{
    publication::dependencies::CatalogPublicationChanges,
    relation_alteration::{
        rewrite_relation_rename_dependents, validate_relation_alter_authority, RelationOwnerAction,
        RelationRenameDependencies, RoleTransferContext,
    },
    sequences::role_ownership::{
        table_owned_sequence_owner_updates, OwnedSequenceSecurityCatalog,
        SequenceSecurityPublication,
    },
};
use crate::catalog::security::roles::dependencies::{prepare_role_owner, RoleDependencyCandidate};
use crate::catalog::{foreign::StoredForeignTable, security::BoundTableSecurity};
use crate::row_locks::{
    binding::{bind_relation, RelationBinding, RelationDefinitionSession},
    RelationLockMode,
};
use std::{collections::BTreeMap, ops::DerefMut};
use uqa_core::RelationIdentity;
use uqa_sql::catalog::resolution::RelationKind;
use uqa_sql::{
    ast::{AlterForeignTableAction, AlterForeignTableStmt},
    catalog::security::ownership::OwnerChangeAuthority,
    catalog::security::table::{rewrite_acl_owner, validate_table_security_invariants},
    schema::relation_alteration::{self, RelationAlterNames},
    SQLError,
};
use uqa_storage::StorageBackendResult;

pub type ForeignMemoryRegistryWrite<'a> =
    Box<dyn DerefMut<Target = BTreeMap<RelationIdentity, Vec<uqa_sql::ResultRow>>> + 'a>;

pub trait ForeignTableAlterCatalog {
    fn contains_table(&self, relation: &RelationIdentity) -> bool;
    fn security(&self, relation: &RelationIdentity) -> Option<BoundTableSecurity>;
    fn table(&self, relation: &RelationIdentity) -> Option<StoredForeignTable>;
}
pub trait ForeignTableAlterAccess {
    fn ensure_owner(&self, name: &str) -> Result<String, SQLError>;
}
pub trait ForeignTableOwnerWriter {
    fn prepare_writer(&self) -> Result<(), SQLError>;
}
pub trait ForeignTableAlterPublication {
    fn persist_definition(
        &self,
        relation: &RelationIdentity,
        table: &StoredForeignTable,
        security: &BoundTableSecurity,
    ) -> StorageBackendResult<()>;
    fn persist_rename(
        &self,
        from: &RelationIdentity,
        to: &RelationIdentity,
    ) -> StorageBackendResult<Option<bool>>;
    fn foreign_catalog(&self) -> crate::catalog::foreign::ForeignCatalog;
    fn publish_foreign_catalog(&self, catalog: crate::catalog::foreign::ForeignCatalog);
    fn memory_tables_write(&self) -> ForeignMemoryRegistryWrite<'_>;
    fn persist_security(
        &self,
        relation: &RelationIdentity,
        security: &BoundTableSecurity,
    ) -> Result<(), SQLError>;
}
mod columns;
pub(crate) use columns::rename as rename_column;

pub struct ForeignTableAlterContext<'a> {
    pub deletion: &'a dyn crate::schema::deletion::CatalogRemovalInputs,
    pub schema_moves: super::relation_alteration::relocation::RelationSchemaContext<'a>,
    pub names: &'a dyn RelationAlterNames,
    pub catalog: &'a dyn ForeignTableAlterCatalog,
    pub authority: crate::catalog::security::table_inquiry::TablePrivilegeContext<'a>,
    pub creation: super::namespaces::relations::RelationCreationContext<'a>,
    pub locks: &'a dyn RelationDefinitionSession,
    pub writer: &'a dyn ForeignTableOwnerWriter,
    pub roles: RoleTransferContext<'a>,
    pub dependencies: &'a dyn RelationRenameDependencies,
    pub owned_sequences: &'a dyn OwnedSequenceSecurityCatalog,
    pub sequence_publication: &'a dyn SequenceSecurityPublication,
    pub publication: &'a dyn ForeignTableAlterPublication,
    pub changes: &'a dyn CatalogPublicationChanges,
    pub notices: &'a crate::query::NoticeQueue,
}
pub type ForeignTableAlterWrite<'a> =
    Box<dyn FnOnce(&ForeignTableAlterContext<'_>) -> Result<(), SQLError> + 'a>;
pub trait ForeignTableAlterTransactions {
    fn with_foreign_table_write(&self, write: ForeignTableAlterWrite<'_>) -> Result<(), SQLError>;
}

pub fn bound_foreign_table_security(
    catalog: &dyn ForeignTableAlterCatalog,
    name: &str,
) -> Result<(RelationIdentity, BoundTableSecurity), SQLError> {
    let relation = RelationIdentity::from_legacy_name(name)
        .map_err(|error| SQLError::Internal(format!("resolve foreign table `{name}`: {error}")))?;
    let security = foreign_table_security(catalog, &relation, name)?;
    Ok((relation, security))
}

fn foreign_table_security(
    catalog: &dyn ForeignTableAlterCatalog,
    relation: &RelationIdentity,
    name: &str,
) -> Result<BoundTableSecurity, SQLError> {
    if !catalog.contains_table(relation) {
        return Err(SQLError::Internal(format!(
            "foreign table `{name}` disappeared"
        )));
    }
    catalog.security(relation).ok_or_else(|| {
        SQLError::Internal(format!(
            "foreign table `{name}` has no loaded security metadata"
        ))
    })
}

pub fn alter_foreign_table(
    transactions: &dyn ForeignTableAlterTransactions,
    statement: &AlterForeignTableStmt,
) -> Result<(), SQLError> {
    transactions.with_foreign_table_write(Box::new(|context| {
        let Some(binding) = bind_relation(
            context.locks,
            RelationLockMode::AccessExclusive,
            false,
            || {
                let Some(target) = relation_alteration::foreign_table_alter_target(
                    context.names.resolve_relation_kind(&statement.name)?,
                    statement,
                    &mut |message| {
                        context.notices.push(uqa_sql::SQLNotice::notice(message));
                    },
                )?
                else {
                    return Ok(None);
                };
                Ok(Some(RelationBinding {
                    name: target.canonical.clone(),
                    object_id: context
                        .catalog
                        .table(&target.relation)
                        .map(|table| table.object_id),
                    value: target,
                }))
            },
            |binding| {
                let target = &binding.value;
                validate_relation_alter_authority(
                    &context.authority,
                    &context.creation,
                    &target.relation,
                    target.kind,
                    matches!(statement.action, AlterForeignTableAction::RenameTo(_)),
                )?;
                target.require_kind(RelationKind::ForeignTable)
            },
        )?
        else {
            return Ok(());
        };
        match &statement.action {
            AlterForeignTableAction::DropColumns(columns) => {
                columns::drop_columns(context, &binding.value.relation, columns)
            }
            AlterForeignTableAction::DropConstraints(constraints) => {
                columns::drop_constraints(context, &binding.value.relation, constraints)
            }
            AlterForeignTableAction::OwnerTo(owner) => {
                let owner = context.roles.bind(owner)?;
                change_foreign_table_owner(
                    context,
                    &binding.value.relation,
                    &owner,
                    RelationOwnerAction::Alter,
                )
            }
            AlterForeignTableAction::RenameTo(new_name) => {
                context.locks.prepare_definition_write()?;
                rename_foreign_table(context, &binding.value.relation, new_name)
            }
            AlterForeignTableAction::SetSchema(schema) => {
                let relation = &binding.value.relation;
                let current = context
                    .catalog
                    .table(relation)
                    .ok_or_else(|| SQLError::Internal("moved foreign table disappeared".into()))?;
                if let Some(target) =
                    context
                        .schema_moves
                        .target(relation, schema, current.persistence)?
                {
                    let relocation =
                        context
                            .schema_moves
                            .prepare(relation, &target, current.object_id)?;
                    rename_foreign_table_to(context, relation, target.clone())?;
                    relocation.publish(&context.schema_moves)?;
                }
                Ok(())
            }
        }
    }))
}

pub(crate) fn change_foreign_table_owner(
    context: &ForeignTableAlterContext<'_>,
    relation: &RelationIdentity,
    owner: &uqa_sql::catalog::roles::identity::RoleBinding,
    action: RelationOwnerAction,
) -> Result<(), SQLError> {
    let name = relation.qualified_name();
    let current_user = context.roles.session.current_role();
    let RoleDependencyCandidate {
        roles,
        memberships,
        value,
        ..
    } = prepare_role_owner(
        context.roles.lock_context(),
        owner,
        || context.writer.prepare_writer(),
        |roles, memberships, new_owner| {
            let bound = foreign_table_security(context.catalog, relation, &name)?;
            let mut security = bound.resolve(roles).map_err(SQLError::Internal)?;
            if security.role_owner == new_owner {
                return Ok(None);
            }
            let authority = OwnerChangeAuthority {
                roles,
                memberships,
                current_user: &current_user,
                new_owner,
            };
            action.authorize(
                &authority,
                context.roles.schemas,
                &security.role_owner,
                relation,
                uqa_sql::catalog::resolution::RelationKind::ForeignTable,
            )?;
            let table = context.catalog.table(relation).ok_or_else(|| {
                SQLError::Internal(format!("foreign table `{name}` disappeared before update"))
            })?;
            rewrite_acl_owner(&mut security, new_owner);
            let columns = table
                .columns
                .iter()
                .map(|column| column.name.clone())
                .collect::<Vec<_>>();
            validate_table_security_invariants(&security, Some(&columns), roles)
                .map_err(|error| SQLError::Internal(format!("foreign table `{name}` produced invalid ownership metadata after owner transfer: {error}")))?;
            Ok(Some((
                table.object_id,
                bound,
                BoundTableSecurity::bind(&security, roles).map_err(SQLError::Internal)?,
            )))
        },
    )?;
    let Some((object_id, previous, mut security)) = value else {
        return Ok(());
    };
    crate::catalog::security::table_ownership::place_owner_replacement(
        context.creation.tuples,
        &previous,
        &mut security,
    )?;
    let sequence_updates = table_owned_sequence_owner_updates(
        context.owned_sequences,
        object_id,
        owner.require_name(&roles)?,
        &roles,
    )?;
    let mut next = context.publication.foreign_catalog();
    next.replace_security(relation, security.clone())?;
    let mut sequence_catalog = context.sequence_publication.sequence_catalog();
    for (sequence, security) in &sequence_updates {
        sequence_catalog.replace_security(sequence, security.clone())?;
    }
    for (sequence, sequence_security) in &sequence_updates {
        context.sequence_publication.persist_security(
            &sequence.qualified_name(),
            sequence,
            sequence_security,
        )?;
    }
    context.publication.persist_security(relation, &security)?;
    context.publication.publish_foreign_catalog(next);
    if !sequence_updates.is_empty() {
        context
            .sequence_publication
            .publish_sequences(sequence_catalog);
    }
    drop(memberships);
    drop(roles);
    context.changes.catalog_registry_changed();
    context.changes.prepared_relation_changed(relation);
    Ok(())
}

fn rename_foreign_table(
    context: &ForeignTableAlterContext<'_>,
    relation: &RelationIdentity,
    new_name: &str,
) -> Result<(), SQLError> {
    let target = relation_alteration::relation_rename_target(
        context.names,
        relation,
        new_name,
        "ALTER FOREIGN TABLE RENAME TO",
    )?;
    rename_foreign_table_to(context, relation, target)
}

/// Move a foreign table into `schema` under its own name while its schema is renamed.
pub fn relocate_foreign_table(
    context: &ForeignTableAlterContext<'_>,
    relation: &RelationIdentity,
    schema: &str,
) -> Result<(), SQLError> {
    let target = RelationIdentity::new(schema, &relation.name);
    if context
        .names
        .relation_kind_at(&target.qualified_name())
        .map_err(|error| {
            SQLError::Internal(format!(
                "check schema rename target `{}`: {error}",
                target.qualified_name()
            ))
        })?
        .is_some()
    {
        return Err(SQLError::Internal(format!(
            "schema rename target `{}` already exists",
            target.qualified_name()
        )));
    }
    rename_foreign_table_to(context, relation, target)
}

fn rename_foreign_table_to(
    context: &ForeignTableAlterContext<'_>,
    relation: &RelationIdentity,
    target: RelationIdentity,
) -> Result<(), SQLError> {
    let current = context
        .catalog
        .table(relation)
        .ok_or_else(|| SQLError::Internal("renamed foreign table disappeared".into()))?;
    let array_name = super::types::relation_arrays::rename(
        &context.creation,
        relation,
        &target,
        current.row_type_array_name.as_deref(),
        current.relation_oids().array_type,
    )?;
    rewrite_relation_rename_dependents(
        context.dependencies,
        current.relation_oids().relation,
        relation,
        &target,
    )
    .map_err(|error| {
        SQLError::Internal(format!(
            "rewrite dependencies while renaming foreign table `{}`: {error}",
            relation.qualified_name()
        ))
    })?;
    let mut next = context.publication.foreign_catalog();
    if next.tables().contains_key(&target) {
        return Err(SQLError::Internal(format!(
            "foreign table rename target `{}` appeared after preflight",
            target.qualified_name()
        )));
    }
    let mut security = next
        .security()
        .get(relation)
        .cloned()
        .ok_or_else(|| SQLError::Internal("renamed foreign authority disappeared".into()))?;
    let mut table = next
        .tables()
        .get(relation)
        .cloned()
        .ok_or_else(|| SQLError::Internal("renamed foreign table disappeared".into()))?;
    table.name = target.qualified_name();
    security.tuple_locations.relation = Some(
        context
            .creation
            .tuples
            .allocate_relation_tuple(
                crate::catalog::identity::tuple_heap::RelationTupleKind::Relation,
            )
            .map_err(|error| {
                crate::storage_errors::storage_error("rename foreign table", &error)
            })?,
    );
    table.row_type_array_name = array_name;
    next.remove(relation)?;
    next.insert(target.clone(), table.clone(), security.clone())?;
    if current.persistence != uqa_sql::ast::RelationPersistence::Temporary
        && context
            .publication
            .persist_rename(relation, &target)
            .map_err(|error| {
                SQLError::Internal(format!(
                    "persist foreign table rename `{}` to `{}`: {error}",
                    relation.qualified_name(),
                    target.qualified_name()
                ))
            })?
            == Some(false)
    {
        return Err(SQLError::Internal(format!(
            "foreign table `{}` disappeared during rename",
            relation.qualified_name()
        )));
    }
    context
        .publication
        .persist_definition(&target, &table, &security)
        .map_err(|error| uqa_sql::catalog::errors::storage_error("foreign array rename", &error))?;
    context.publication.publish_foreign_catalog(next);
    let mut memory_tables = context.publication.memory_tables_write();
    if let Some(rows) = memory_tables.remove(relation) {
        memory_tables.insert(target.clone(), rows);
    }
    drop(memory_tables);
    context.changes.catalog_registry_changed();
    context.changes.prepared_relation_changed(&target);
    Ok(())
}
