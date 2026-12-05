//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind role incarnations and retain their locks for changes to objects owned by those roles.

use crate::catalog::{
    projection::CatalogDependencies,
    security::{role_lifecycle::context::RoleExecutionContext, roles::locking::RoleLockContext},
};
use crate::row_locks::RelationLockMode;
use std::collections::{BTreeMap, BTreeSet};
use uqa_core::catalog_role::RoleIdentity;
use uqa_sql::{
    ast::RoleSpecification,
    catalog::roles::{identity::RoleBinding, resolve_role_specification, role_inherits},
    SQLError,
};

#[derive(Clone, Copy)]
pub(super) enum OwnershipAction {
    Drop,
    Reassign,
}

impl OwnershipAction {
    fn verb(self) -> &'static str {
        match self {
            Self::Drop => "drop",
            Self::Reassign => "reassign",
        }
    }

    pub(super) fn reject_pinned(
        self,
        role: &RoleBinding,
        context: &RoleExecutionContext<'_>,
    ) -> Result<(), SQLError> {
        if CatalogDependencies::role_is_pinned(role.oid) {
            let operation = match self {
                Self::Drop => "drop objects",
                Self::Reassign => "reassign ownership of objects",
            };
            let definitions = context.analysis.roles.role_definitions();
            let name = uqa_sql::expr::quote_ident(role.require_name(&definitions)?);
            return Err(SQLError::Routine {
                sqlstate: "2BP01".into(),
                message: format!("cannot {operation} owned by role {name} because they are required by the database system"),
            });
        }
        Ok(())
    }
}

pub(super) struct SourceRoles(Vec<RoleBinding>);

pub(super) struct Targets {
    pub(super) names: BTreeSet<String>,
    pub(super) oids: BTreeSet<u32>,
    pub(super) identities: BTreeSet<RoleIdentity>,
}

impl SourceRoles {
    pub(super) fn resolve(
        context: &RoleExecutionContext<'_>,
        specifications: &[RoleSpecification],
    ) -> Result<Self, SQLError> {
        let definitions = context.analysis.roles.role_definitions();
        specifications
            .iter()
            .map(|spec| resolve_role_specification(context.analysis.names, spec).bind(&definitions))
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }

    pub(super) fn lock(
        &self,
        context: &RoleExecutionContext<'_>,
        action: OwnershipAction,
        recipient: Option<&RoleBinding>,
    ) -> Result<(), SQLError> {
        let locks = RoleLockContext {
            roles: context.analysis.roles,
            session: context.locks,
        };
        // Opposite transfers acquire the same role locks in the same order.
        let mut ordered = BTreeMap::new();
        if let Some(role) = recipient {
            ordered.insert(role.oid, (role, RelationLockMode::AccessShare));
        }
        for role in &self.0 {
            ordered.insert(role.oid, (role, RelationLockMode::AccessExclusive));
        }
        for (role, mode) in ordered.into_values() {
            locks.lock(role, mode)?;
        }
        let definitions = context.analysis.roles.role_definitions();
        let memberships = context.analysis.roles.role_memberships();
        let current = context.analysis.names.current_role();
        for role in &self.0 {
            if !role_inherits(&definitions, &memberships, &current, role) {
                let name = role.require_name(&definitions)?;
                let verb = action.verb();
                return Err(SQLError::Diagnostic {
                    sqlstate: "42501".into(),
                    message: format!("permission denied to {verb} objects"),
                    detail: Some(format!("Only roles with privileges of role \"{name}\" may {verb} objects owned by it.")),
                    hint: None,
                });
            }
        }
        Ok(())
    }

    pub(super) fn drop_targets(
        &self,
        context: &RoleExecutionContext<'_>,
    ) -> Result<Targets, SQLError> {
        let definitions = context.analysis.roles.role_definitions();
        let names = self
            .0
            .iter()
            .map(|role| role.require_name(&definitions).map(str::to_owned))
            .collect::<Result<_, _>>()?;
        Ok(Targets {
            names,
            oids: self.0.iter().map(|role| role.oid).collect(),
            identities: self.0.iter().map(RoleBinding::identity).collect(),
        })
    }

    pub(super) fn ordered(&self) -> impl Iterator<Item = &RoleBinding> {
        self.0.iter()
    }
}
