//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Execute view options, owner changes and renames within the caller's catalog transaction.
use super::{
    publication::dependencies::CatalogPublicationChanges,
    relation_alteration::{
        rewrite_relation_rename_dependents, validate_relation_alter_authority,
        RelationRenameDependencies, RoleTransferContext,
    },
};
use crate::catalog::security::roles::dependencies::{prepare_role_owner, RoleDependencyCandidate};
use crate::catalog::view::ViewPublication;
use crate::catalog::view::{catalog_view_row, StoredView};
use crate::row_locks::binding::{bind_relation, RelationBinding, RelationDefinitionSession};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{AlterViewAction, AlterViewKind, AlterViewStmt, RelationPersistence},
    catalog::security::ownership::OwnerChangeAuthority,
    catalog::security::table::{rewrite_acl_owner, validate_table_security_invariants},
    schema::relation_alteration::{self, RelationAlterNames},
    semantics::view_rewrite::{context::ViewRewriteContext, validate_view_definition_check_option},
    SQLError,
};
use uqa_storage::StorageBackendResult;

mod columns;
pub use columns::{ViewColumnRenameContext, ViewColumnRenameInputs};

pub use crate::catalog::view::ViewRegistryWrite;

pub trait ViewAlterCatalog {
    fn view(&self, relation: &RelationIdentity) -> Option<StoredView>;
    fn persistence(&self, relation: &RelationIdentity) -> Option<RelationPersistence>;
}
pub trait ViewAlterAccess {
    fn ensure_owner(&self, name: &str, view: &StoredView) -> Result<String, SQLError>;
}
pub trait ViewAlterPublication: ViewPublication {
    fn persist_rename(
        &self,
        from: &RelationIdentity,
        to: &RelationIdentity,
    ) -> StorageBackendResult<Option<bool>>;
}

pub struct ViewAlterContext<'a> {
    pub schema_moves: super::relation_alteration::relocation::RelationSchemaContext<'a>,
    pub names: &'a dyn RelationAlterNames,
    pub catalog: &'a dyn ViewAlterCatalog,
    pub authority: crate::catalog::security::table_inquiry::TablePrivilegeContext<'a>,
    pub creation: super::namespaces::relations::RelationCreationContext<'a>,
    pub locks: &'a dyn RelationDefinitionSession,
    pub roles: RoleTransferContext<'a>,
    pub dependencies: &'a dyn RelationRenameDependencies,
    pub column_dependencies: &'a dyn ViewColumnRenameInputs,
    pub publication: &'a dyn ViewAlterPublication,
    pub changes: &'a dyn CatalogPublicationChanges,
    pub rewrite: ViewRewriteContext<'a>,
    pub notices: &'a crate::query::NoticeQueue,
}
pub type ViewAlterWrite<'a> = Box<dyn FnOnce(&ViewAlterContext<'_>) -> Result<(), SQLError> + 'a>;
pub trait ViewAlterTransactions {
    fn with_view_write(&self, write: ViewAlterWrite<'_>) -> Result<(), SQLError>;
}

pub fn alter_view(
    transactions: &dyn ViewAlterTransactions,
    statement: &AlterViewStmt,
) -> Result<(), SQLError> {
    transactions.with_view_write(Box::new(|context| execute_alter_view(context, statement)))
}

fn execute_alter_view(
    context: &ViewAlterContext<'_>,
    statement: &AlterViewStmt,
) -> Result<(), SQLError> {
    let Some(binding) = bind_relation(
        context.locks,
        relation_alteration::view_alter_lock_mode(statement).into(),
        false,
        || {
            let Some(target) = relation_alteration::view_alter_target(
                context.names.resolve_relation_kind(&statement.name)?,
                statement,
                &mut |message| {
                    context.notices.push(uqa_sql::SQLNotice::notice(message));
                },
            )?
            else {
                return Ok(None);
            };
            let view = context.catalog.view(&target.relation);
            Ok(Some(RelationBinding {
                name: target.canonical.clone(),
                object_id: view.as_ref().map(|view| view.object_id),
                value: (target, view),
            }))
        },
        |binding| {
            let target = &binding.value.0;
            validate_relation_alter_authority(
                &context.authority,
                &context.creation,
                &target.relation,
                target.kind,
                matches!(statement.action, AlterViewAction::RenameTo(_)),
            )?;
            target.require_kind(statement.kind.into())
        },
    )?
    else {
        return Ok(());
    };
    let (target, view) = binding.value;
    let mut view = view.ok_or_else(|| {
        SQLError::Internal(format!(
            "{} `{}` disappeared",
            target.kind, target.canonical
        ))
    })?;
    let relation = &target.relation;
    let canonical = &target.canonical;
    let expected_kind = target.kind.description();
    if let AlterViewAction::OwnerTo(owner) = &statement.action {
        let owner = context.roles.bind(owner)?;
        return change_view_owner(
            context,
            relation,
            canonical,
            target.kind,
            &owner,
            super::relation_alteration::RelationOwnerAction::Alter,
        );
    }
    context.locks.prepare_definition_write()?;
    match &statement.action {
        AlterViewAction::Set(changes) => {
            relation_alteration::set_view_options(&mut view.options, changes);
        }
        AlterViewAction::Reset(names) => {
            relation_alteration::reset_view_options(&mut view.options, names);
        }
        AlterViewAction::OwnerTo(_) => unreachable!("owner changes prepare their role dependency"),
        AlterViewAction::RenameTo(new_name) => {
            return rename_view(context, relation, new_name, expected_kind);
        }
        AlterViewAction::RenameColumn { from, to } => {
            return columns::rename(context, relation, view, from, to);
        }
        AlterViewAction::SetSchema(schema) => {
            if let Some(target) = context
                .schema_moves
                .target(relation, schema, view.persistence)?
            {
                let relocation = context
                    .schema_moves
                    .prepare(relation, &target, view.object_id)?;
                rename_view_to(context, relation, target.clone(), expected_kind)?;
                relocation.publish(&context.schema_moves)?;
            }
            return Ok(());
        }
    }
    if statement.kind == AlterViewKind::View {
        validate_view_definition_check_option(
            context.rewrite,
            canonical,
            &view.rewrite_definition(),
        )?;
    }
    publish_altered_view(context, relation, canonical, expected_kind, view)?;
    context.changes.catalog_registry_changed();
    Ok(())
}

fn publish_altered_view(
    context: &ViewAlterContext<'_>,
    relation: &RelationIdentity,
    canonical: &str,
    expected_kind: &str,
    view: StoredView,
) -> Result<(), SQLError> {
    let change = crate::statement::prepared::invalidation::PreparedCatalogChange::Relation(
        view.relation_oids().relation,
    );
    let mut next = (**context.publication.views_read()).clone();
    next.insert(relation.clone(), view)?;
    let view = &next[relation];
    if view.persistence != RelationPersistence::Temporary && context.publication.has_catalog() {
        context
            .publication
            .save_view(&catalog_view_row(relation, view).map_err(|error| {
                SQLError::Internal(format!(
                    "serialize altered {expected_kind} `{canonical}`: {error}"
                ))
            })?)
            .map_err(|error| {
                SQLError::Internal(format!(
                    "persist altered {expected_kind} `{canonical}`: {error}"
                ))
            })?;
    }
    **context.publication.views_write() = next;
    context.changes.prepared_catalog_changed(change);
    Ok(())
}

pub(crate) fn change_view_owner(
    context: &ViewAlterContext<'_>,
    relation: &RelationIdentity,
    canonical_name: &str,
    kind: uqa_sql::catalog::resolution::RelationKind,
    owner: &uqa_sql::catalog::roles::identity::RoleBinding,
    action: super::relation_alteration::RelationOwnerAction,
) -> Result<(), SQLError> {
    let current_user = context.roles.session.current_role();
    let RoleDependencyCandidate {
        roles,
        memberships,
        value,
        ..
    } = prepare_role_owner(
        context.roles.lock_context(),
        owner,
        || context.locks.prepare_definition_write(),
        |roles, memberships, new_owner| {
            let view = context.catalog.view(relation).ok_or_else(|| {
                SQLError::Internal(format!(
                    "{kind} `{canonical_name}` disappeared during owner change"
                ))
            })?;
            if view.security.role_owner == owner.identity() {
                return Ok(None);
            }
            let authority = OwnerChangeAuthority {
                roles,
                memberships,
                current_user: &current_user,
                new_owner,
            };
            let mut security = view.security.resolve(roles).map_err(SQLError::Internal)?;
            action.authorize(
                &authority,
                context.roles.schemas,
                &security.role_owner,
                relation,
                kind,
            )?;
            rewrite_acl_owner(&mut security, new_owner);
            let output_columns = view.output_columns.as_deref().ok_or_else(|| {
                SQLError::Internal(format!(
                    "loaded view `{canonical_name}` has no durable public column metadata"
                ))
            })?;
            validate_table_security_invariants(&security, Some(output_columns), roles)
                .map_err(|error| SQLError::Internal(format!("view `{canonical_name}` produced invalid privilege metadata after owner transfer: {error}")))?;
            let next = uqa_sql::catalog::security::BoundTableSecurity::bind(&security, roles)
                .map_err(SQLError::Internal)?;
            Ok(Some((view, next)))
        },
    )?;
    let Some((mut view, mut security)) = value else {
        return Ok(());
    };
    crate::catalog::security::table_ownership::place_owner_replacement(
        context.creation.tuples,
        &view.security,
        &mut security,
    )?;
    view.set_security(security);
    publish_altered_view(context, relation, canonical_name, kind.description(), view)?;
    drop(memberships);
    drop(roles);
    context.changes.catalog_registry_changed();
    Ok(())
}

fn rename_view(
    context: &ViewAlterContext<'_>,
    relation: &RelationIdentity,
    new_name: &str,
    expected_kind: &str,
) -> Result<(), SQLError> {
    let target = relation_alteration::relation_rename_target(
        context.names,
        relation,
        new_name,
        "ALTER VIEW RENAME TO",
    )?;
    rename_view_to(context, relation, target, expected_kind)
}

/// Move a view into `schema` under its own name while its schema is renamed: the destination holds no relation of that name, so only the move itself is performed.
pub fn relocate_view(
    context: &ViewAlterContext<'_>,
    relation: &RelationIdentity,
    schema: &str,
    expected_kind: &str,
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
    rename_view_to(context, relation, target, expected_kind)
}

fn rename_view_to(
    context: &ViewAlterContext<'_>,
    relation: &RelationIdentity,
    target: RelationIdentity,
    expected_kind: &str,
) -> Result<(), SQLError> {
    let current = context
        .catalog
        .view(relation)
        .ok_or_else(|| SQLError::Internal("renamed view disappeared".into()))?;
    let array_name = super::types::relation_arrays::rename(
        &context.creation,
        relation,
        &target,
        current.row_type_array_name.as_deref(),
        current.relation_oids().array_type,
    )?;
    rewrite_relation_rename_dependents(context.dependencies, relation, &target).map_err(
        |error| {
            SQLError::Internal(format!(
                "rewrite dependencies while renaming {expected_kind} `{}`: {error}",
                relation.qualified_name()
            ))
        },
    )?;
    let persistent = context
        .catalog
        .persistence(relation)
        .is_some_and(|persistence| persistence != RelationPersistence::Temporary);
    let location = context
        .creation
        .tuples
        .allocate_relation_tuple(crate::catalog::identity::tuple_heap::RelationTupleKind::Relation)
        .map_err(|error| crate::storage_errors::storage_error("rename view", &error))?;
    let mut views = context.publication.views_write();
    if views.contains_key(&target) {
        return Err(SQLError::Internal(format!(
            "{expected_kind} rename target `{}` appeared after preflight",
            target.qualified_name()
        )));
    }
    let mut view = views.get(relation).cloned().ok_or_else(|| {
        SQLError::Internal(format!(
            "{expected_kind} `{}` disappeared during rename",
            relation.qualified_name()
        ))
    })?;
    view.row_type_array_name = array_name;
    view.security.tuple_locations.relation = Some(location);
    let change = crate::statement::prepared::invalidation::PreparedCatalogChange::Relation(
        view.relation_oids().relation,
    );
    let mut next = (**views).clone();
    next.remove(relation)?;
    next.insert(target.clone(), view)?;
    if persistent
        && context
            .publication
            .persist_rename(relation, &target)
            .map_err(|error| {
                SQLError::Internal(format!(
                    "persist {expected_kind} rename `{}` to `{}`: {error}",
                    relation.qualified_name(),
                    target.qualified_name()
                ))
            })?
            == Some(false)
    {
        return Err(SQLError::Internal(format!(
            "{expected_kind} `{}` disappeared during rename",
            relation.qualified_name()
        )));
    }
    if persistent {
        context
            .publication
            .save_view(
                &crate::catalog::view::catalog_view_row(&target, &next[&target])
                    .map_err(|error| SQLError::Internal(error.to_string()))?,
            )
            .map_err(|error| {
                uqa_sql::catalog::errors::storage_error("view array rename", &error)
            })?;
    }
    **views = next;
    drop(views);
    context.changes.catalog_registry_changed();
    context.changes.prepared_catalog_changed(change);
    Ok(())
}
