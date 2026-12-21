//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind, lock and publish table-owned row security in the existing definition transaction.

use super::{
    binding::TableAlterBindingContext, ddl_storage_error, entry::TableAlterEntryContext,
    TableAlterContext,
};
use crate::{
    catalog::security::roles::locking::RoleLockContext,
    row_locks::{
        binding::{bind_relation, RelationBinding},
        RelationLockMode,
    },
    schema::{
        publication::{current_table_state, SchemaPublicationContext, TableSchemaState},
        relation_alteration::validate_relation_alter_authority,
    },
};
use uqa_sql::{
    ast::{RowPolicyAction, RowPolicyStmt},
    binding::stored_relations::bind_predicate_relation_dependencies,
    catalog::{
        resolution::{RelationKind, RelationLookupMode},
        roles::{RoleIdentity, RoleReference},
        row_security::{PolicyDefinitionChange, PolicyRoles, TableRowSecurity},
    },
    schema::{
        constraint_metadata::CatalogOidClass, relation_alteration::RelationAlterTarget,
        SchemaBindingContext,
    },
    SQLError, SQLNotice, SQLResult,
};

use std::collections::BTreeSet;
use uqa_core::RelationIdentity;
use uqa_sql::catalog::resolution::{AttachedObject::Policy, AttachmentTarget};

pub fn run<S: Clone + 'static>(
    entry: &TableAlterEntryContext<'_, S>,
    statement: &RowPolicyStmt,
) -> Result<SQLResult, SQLError> {
    let notice = |notice| entry.notices.push(notice);
    let roles = bind_policy_roles(entry, &statement.action)?;
    let requested = statement.table.local_relation_name()?;
    let Some(target) = bind_target(&entry.binding, statement, &requested)? else {
        return Ok(SQLResult::empty());
    };
    let dropping = matches!(statement.action, RowPolicyAction::Drop { .. });
    entry.tables.with_table_write(Box::new(move |tables| {
        let publication = &tables.constraints.publication;
        let tag = statement.action.command_tag();
        let state = publication
            .catalog
            .table_state(&target.canonical)
            .map_err(|e| ddl_storage_error(tag, e))?
            .ok_or_else(|| SQLError::UnknownTable(target.canonical.clone()))?;
        let mut constraints = state.constraints();
        if dropping
            && constraints
                .row_security
                .policies
                .iter()
                .any(|policy| policy.name == statement.name)
        {
            validate_authority(&tables.binding, &target)?;
        }
        let action = statement.action.clone().try_map_clauses(|clauses| {
            let columns = state.columns();
            let binding = publication.bindings.bindings.binding_scope()?;
            let scope = SchemaBindingContext {
                catalog: publication.bindings.schema,
                binding: &binding.context(),
            };
            clauses.try_map_predicates(|mut expr| {
                bind_predicate_relation_dependencies(
                    tables.stored_relations,
                    &mut expr,
                    RelationLookupMode::Dynamic,
                    tag,
                )?;
                uqa_sql::schema::constraints::bind_row_policy(
                    &scope,
                    &target.relation,
                    &columns,
                    &mut expr,
                )?;
                tables.catalog.bind_policy_predicate(&target.relation, expr)
            })
        })?;
        lock_roles(tables, roles.as_ref())?;
        let changed = constraints.row_security.change_policy(
            AttachmentTarget {
                relation: &target.relation,
                requested: &requested,
            },
            statement.name.clone(),
            action,
            roles,
            || {
                let oid = publication
                    .identity_allocator()
                    .allocate_catalog_oid_matching(CatalogOidClass::Policy, |_| true)?;
                u32::try_from(oid).map_err(|_| {
                    SQLError::Internal("allocated policy OID exceeds its catalog type".into())
                })
            },
            notice,
        )?;
        if changed {
            tables.binding.locks.prepare_definition_write()?;
            publish(
                publication,
                &target.relation,
                state.as_ref(),
                constraints.row_security,
                tag,
            )?;
        }
        Ok(SQLResult::empty())
    }))
}

fn bind_policy_roles<S: Clone + 'static>(
    entry: &TableAlterEntryContext<'_, S>,
    action: &RowPolicyAction,
) -> Result<Option<PolicyRoles>, SQLError> {
    if let RowPolicyAction::Create {
        command, clauses, ..
    } = action
    {
        PolicyDefinitionChange::Create.validate(*command, clauses)?;
    }
    action
        .clauses()
        .filter(|clauses| !clauses.roles.is_empty())
        .map(|clauses| {
            let definitions = entry.binding.authority.roles.inquiry_role_definitions()?;
            PolicyRoles::bind(
                &clauses.roles,
                entry.binding.authority.names,
                &definitions,
                |notice| entry.notices.push(notice),
            )
        })
        .transpose()
}

fn bind_target(
    binding: &TableAlterBindingContext<'_>,
    statement: &RowPolicyStmt,
    requested: &str,
) -> Result<Option<RelationAlterTarget>, SQLError> {
    let notice = |notice| binding.notices.push(notice);
    let target = bind_relation(
        binding.locks,
        RelationLockMode::AccessExclusive,
        false,
        || {
            let mut resolution = binding.names.resolve_relation_kind(requested)?;
            if let RowPolicyAction::Drop { if_exists, .. } = statement.action {
                let Some(found) = resolution.for_attached_object_drop(requested, if_exists, notice)
                else {
                    return Ok(None);
                };
                resolution = found;
            }
            let Some(target) =
                RelationAlterTarget::resolve(resolution, requested, false, &mut |message| {
                    notice(SQLNotice::notice(message));
                })?
            else {
                return Ok(None);
            };
            Ok(Some(RelationBinding {
                object_id: binding.catalog.relation_object_id(&target.canonical)?,
                name: target.canonical.clone(),
                value: target,
            }))
        },
        |target| {
            if matches!(statement.action, RowPolicyAction::Drop { .. }) {
                return Ok(());
            }
            validate_authority(binding, &target.value)
        },
    )?;
    let Some(target) = target.map(|target| target.value) else {
        return Ok(None);
    };
    if let RowPolicyAction::Drop { if_exists, .. } = statement.action {
        if target.kind != RelationKind::Table
            || uqa_sql::catalog::SystemRelation::at(&target.relation.schema, &target.relation.name)
                .is_some()
        {
            let kind = binding
                .authority
                .catalog
                .bound_relation_catalog_kind(&target.relation, target.kind)?;
            if kind.cannot_open_as_table() {
                return Err(uqa_sql::catalog::analysis::UnopenableRelation {
                    name: target.relation.name,
                    kind,
                }
                .error());
            }
            Policy.missing_drop(
                AttachmentTarget {
                    relation: &target.relation,
                    requested,
                },
                &statement.name,
                if_exists,
                notice,
            )?;
            return Ok(None);
        }
    }
    Ok(Some(target))
}

fn validate_authority(
    binding: &TableAlterBindingContext<'_>,
    target: &RelationAlterTarget,
) -> Result<(), SQLError> {
    validate_relation_alter_authority(
        &binding.authority,
        &binding.creation,
        &target.relation,
        target.kind,
        false,
    )?;
    if target.kind != RelationKind::Table {
        return Err(SQLError::Routine {
            sqlstate: "42809".into(),
            message: format!("\"{}\" is not a table", target.relation.name),
        });
    }
    Ok(())
}

fn lock_roles<S: Clone + 'static>(
    tables: &TableAlterContext<'_, S>,
    roles: Option<&PolicyRoles>,
) -> Result<(), SQLError> {
    let Some(PolicyRoles::Roles(roles)) = roles else {
        return Ok(());
    };
    let locks = RoleLockContext {
        roles: tables.binding.authority.roles,
        session: tables.constraints.publication.identities.locks,
    };
    let unique: std::collections::BTreeSet<_> = roles
        .iter()
        .copied()
        .filter(|role| *role != RoleIdentity::BOOTSTRAP)
        .collect();
    for identity in unique {
        let bound = {
            let definitions = locks.roles.inquiry_role_definitions()?;
            RoleReference::from_identity(identity, &definitions)?.bind(&definitions)?
        };
        locks.lock(&bound, RelationLockMode::AccessShare)?;
    }
    Ok(())
}

pub(super) fn set_flags(
    context: &SchemaPublicationContext<'_>,
    table: &str,
    setting: uqa_sql::ast::RowSecuritySetting,
) -> Result<(), SQLError> {
    let command = setting.command_label();
    let relation =
        uqa_core::RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
    change_locked(context, &relation, command, |security| {
        match setting {
            uqa_sql::ast::RowSecuritySetting::Enabled(enabled) => security.enabled = enabled,
            uqa_sql::ast::RowSecuritySetting::Forced(forced) => security.forced = forced,
        }
        Ok(PolicyChange::Publish)
    })
    .map(|_| ())
}

/// Remove the policy selected by the dependency planner while its table is locked.
pub(crate) fn remove_dependent(
    context: &SchemaPublicationContext<'_>,
    relation: &RelationIdentity,
    oid: u32,
) -> Result<(), SQLError> {
    change_locked(context, relation, "DROP POLICY", |security| {
        let position = security
            .policies
            .iter()
            .position(|policy| policy.oid == oid)
            .ok_or_else(|| SQLError::Internal(format!("could not find tuple for policy {oid}")))?;
        security.policies.remove(position);
        Ok(PolicyChange::Publish)
    })
    .map(|_| ())
}

#[derive(PartialEq, Eq)]
enum PolicyChange {
    Unchanged,
    Publish,
    Drop,
}

/// Return whether the policy must join the ordinary deletion plan after losing its last recipient.
pub(crate) fn remove_roles(
    context: &SchemaPublicationContext<'_>,
    relation: &RelationIdentity,
    oid: u32,
    removed: &BTreeSet<RoleIdentity>,
) -> Result<bool, SQLError> {
    change_locked(context, relation, "DROP OWNED", |security| {
        let Some(policy) = security
            .policies
            .iter_mut()
            .find(|policy| policy.oid == oid)
        else {
            return Ok(PolicyChange::Unchanged);
        };
        let PolicyRoles::Roles(roles) = &mut policy.roles else {
            return Ok(PolicyChange::Unchanged);
        };
        let before = roles.len();
        roles.retain(|role| !removed.contains(role));
        Ok(if roles.len() == before {
            PolicyChange::Unchanged
        } else if roles.is_empty() {
            PolicyChange::Drop
        } else {
            PolicyChange::Publish
        })
    })
    .map(|change| change == PolicyChange::Drop)
}

fn change_locked(
    context: &SchemaPublicationContext<'_>,
    relation: &RelationIdentity,
    command: &str,
    change: impl FnOnce(&mut TableRowSecurity) -> Result<PolicyChange, SQLError>,
) -> Result<PolicyChange, SQLError> {
    let table = relation.qualified_name();
    let state = context
        .catalog
        .table_state(&table)
        .map_err(|e| ddl_storage_error(command, e))?
        .ok_or(SQLError::UnknownTable(table))?;
    let mut security = state.constraints().row_security;
    let result = change(&mut security)?;
    if result == PolicyChange::Publish {
        publish(context, relation, state.as_ref(), security, command)?;
    }
    Ok(result)
}

fn publish(
    context: &SchemaPublicationContext<'_>,
    relation: &uqa_core::RelationIdentity,
    retained: &dyn TableSchemaState,
    security: TableRowSecurity,
    command: &str,
) -> Result<(), SQLError> {
    let state = current_table_state(context.catalog, &relation.qualified_name(), retained)
        .map_err(|e| ddl_storage_error(command, e))?;
    let mut declaration = state.constraints();
    declaration.row_security = security;
    state
        .persist_candidate(&state.columns(), &declaration)
        .map_err(|e| ddl_storage_error(command, e))?;
    state
        .publish_row_security(declaration.row_security)
        .map_err(|e| ddl_storage_error(command, e))?;
    context.changes.prepared_relation_changed(relation);
    context.changes.table_catalog_changed();
    Ok(())
}
