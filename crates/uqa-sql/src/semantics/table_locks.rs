//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Explicit relation-lock authorization and stored-view target scope.

use crate::catalog::roles::RoleReference;
use crate::{
    ast::{LockTableTarget, TableLockMode},
    binding::{production::BindingNameSet, view_dependencies::visit_relation_lock_inputs},
    catalog::{
        roles::guards::RoleCatalogGuards,
        security::{
            table::{role_has_table_privilege, TableACLPrivilege},
            BoundTableSecurity,
        },
    },
    plan::{PlanRef, QueryPlan},
    SQLError,
};
use uqa_core::memory::ProductionControl;

pub fn ensure_lock_privilege(
    roles: &dyn RoleCatalogGuards,
    security: &BoundTableSecurity,
    subject: &RoleReference,
    mode: TableLockMode,
    name: &str,
    kind: &str,
) -> Result<(), SQLError> {
    let definitions = roles.role_definitions();
    let memberships = roles.role_memberships();
    let security = security.resolve(&definitions).map_err(SQLError::Internal)?;
    let system = crate::catalog::SystemRelation::from_qualified_name(name);
    if TableACLPrivilege::ALL.into_iter().any(|privilege| {
        lock_privilege_permits(privilege, mode)
            && system.map_or_else(
                || {
                    role_has_table_privilege(
                        &security,
                        subject,
                        privilege,
                        &definitions,
                        &memberships,
                    )
                },
                |relation| {
                    crate::catalog::security::system_relations::has_table_privilege(
                        relation,
                        &security,
                        subject,
                        crate::catalog::security::table::TablePrivilegeCheck {
                            privilege,
                            grant_option: false,
                        },
                        &definitions,
                        &memberships,
                    )
                },
            )
    }) {
        return Ok(());
    }
    let (_, local) =
        uqa_core::RelationIdentity::parse_reference(name).map_err(SQLError::Internal)?;
    Err(SQLError::Routine {
        sqlstate: "42501".into(),
        message: format!("permission denied for {kind} {local}"),
    })
}

pub fn lock_privilege_permits(privilege: TableACLPrivilege, mode: TableLockMode) -> bool {
    match privilege {
        TableACLPrivilege::Maintain
        | TableACLPrivilege::Update
        | TableACLPrivilege::Delete
        | TableACLPrivilege::Truncate => true,
        TableACLPrivilege::Select => mode == TableLockMode::AccessShare,
        TableACLPrivilege::Insert => matches!(
            mode,
            TableLockMode::AccessShare | TableLockMode::RowShare | TableLockMode::RowExclusive
        ),
        TableACLPrivilege::References | TableACLPrivilege::Trigger => false,
    }
}

pub fn view_lock_targets(query: &QueryPlan) -> Result<Vec<LockTableTarget>, SQLError> {
    let mut targets = Vec::new();
    let control = ProductionControl::uncontrolled();
    visit_relation_lock_inputs(
        PlanRef::Query(query),
        &BindingNameSet::new(),
        &control,
        &mut |input, _| {
            input.visit_names(&control, |name, include_descendants| {
                targets.push(LockTableTarget {
                    name: name.into(),
                    include_descendants,
                });
                Ok(())
            })
        },
    )?;
    Ok(targets)
}

#[cfg(test)]
mod tests;
