//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read live ACL tuples after catalog waits without retaining obsolete registry guards.

use super::{context::TableGrantContext, targets::system_target};
use uqa_sql::catalog::resolution::RelationKind;
use uqa_sql::{
    catalog::{
        relation_attributes,
        security::{table_grants::ResolvedTableGrantTarget, BoundTableSecurity},
    },
    SQLError,
};

pub(super) struct GrantRelation {
    pub columns: Vec<(i16, String)>,
    pub security: BoundTableSecurity,
}

pub(super) fn replaces_attribute(
    context: &TableGrantContext<'_>,
    statement: &uqa_sql::ast::GrantTableStmt,
    target: &ResolvedTableGrantTarget,
    column: &str,
    command_roles: &mut uqa_sql::catalog::security::acl_command::ACLCommandRoles,
) -> Result<bool, SQLError> {
    let current = security(context, target)?.security;
    let roles = context.roles.role_definitions();
    let resolved = super::prepared::resolve_roles(context, statement, command_roles, &roles)?;
    let memberships = context.roles.role_memberships();
    let requested =
        uqa_sql::catalog::security::table::requested_acl_privileges(&statement.privileges)?;
    let application = uqa_sql::catalog::security::table_grants::TableGrantApplication {
        statement,
        grantees: &resolved.grantees,
        requested: &requested,
        current_user: &resolved.current_user,
        roles: &roles,
        memberships: &memberships,
    };
    let before = current.resolve(&roles).map_err(SQLError::Internal)?;
    application.replaces_attribute(&before, column)
}

pub(super) fn security(
    context: &TableGrantContext<'_>,
    target: &ResolvedTableGrantTarget,
) -> Result<GrantRelation, SQLError> {
    if let Some(system) = system_target(target) {
        return Ok(GrantRelation {
            columns: relation_attributes::consecutive_names(system.column_names())?,
            security: context.system.system_relation_security(system),
        });
    }
    let missing = || SQLError::Internal(format!("GRANT target `{}` disappeared", target.name));
    match target.kind {
        RelationKind::Table => {
            let tables = context.tables.tables();
            let table = tables.retained(&target.relation).ok_or_else(missing)?;
            Ok(GrantRelation {
                columns: table.numbered_column_names()?,
                security: table.security(),
            })
        }
        RelationKind::View | RelationKind::MaterializedView => {
            let views = context.registry.views();
            let view = views.get(&target.relation).ok_or_else(missing)?;
            let names = view
                .output_columns
                .clone()
                .ok_or_else(|| SQLError::Internal("GRANT view has no public columns".into()))?;
            Ok(GrantRelation {
                columns: relation_attributes::consecutive_names(names)?,
                security: view.security(),
            })
        }
        RelationKind::ForeignTable => {
            let catalog = context.registry.foreign_catalog();
            let table = catalog.tables().get(&target.relation).ok_or_else(missing)?;
            let security = catalog
                .security()
                .get(&target.relation)
                .cloned()
                .ok_or_else(missing)?;
            Ok(GrantRelation {
                columns: relation_attributes::column_names(&table.columns)?,
                security,
            })
        }
        _ => Err(SQLError::Internal(
            "non-table relation in ACL tuple locking".into(),
        )),
    }
}

/// A relation definition can absorb an ACL record on a heap rewrite. Its row
/// keeps the same heap position until the next replacement. System overrides
/// remain independent records for their entire lifetime.
#[derive(PartialEq, Eq)]
pub(super) enum GrantTuple {
    Stored(uqa_core::TupleLocation),
    System([u8; 16]),
}

pub(super) fn grant_tuple(
    context: &TableGrantContext<'_>,
    target: &ResolvedTableGrantTarget,
    column: Option<&str>,
) -> Result<Option<GrantTuple>, SQLError> {
    if let Some(system) = system_target(target) {
        return Ok(
            super::super::system_relations::tuple_revision(context.system, system, column)
                .map(GrantTuple::System),
        );
    }
    Ok(security(context, target)?
        .security
        .tuple_locations
        .get(column)
        .map(GrantTuple::Stored))
}
