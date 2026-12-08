//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Authorize immutable routine identities against one retained ACL and role snapshot.

use crate::catalog::security::roles::persistence::RoleCatalogSnapshot;
use crate::catalog::{
    context::CatalogContext, projection::BuiltinRoutineIdentity, CatalogReadView,
};
use uqa_core::memory::RetainedValue;
use uqa_sql::catalog::{
    roles::RoleDefinitions, security::builtin_routines::BuiltinRoutineSecurities,
};
use uqa_sql::{
    ast::FunctionBinding,
    catalog::{
        roles::{identity::RoleSubject, RoleReference},
        security::builtin_routines::BuiltinRoutineExecution,
    },
    SQLError,
};

mod production;

#[derive(Clone)]
pub struct BuiltinRoutinePermissions {
    restricted: Option<RestrictedAuthority>,
}

#[derive(Clone)]
struct RestrictedAuthority {
    roles: RoleCatalogSnapshot,
    overrides: RetainedValue<BuiltinRoutineSecurities>,
    current_role: RoleReference,
}

impl std::fmt::Debug for BuiltinRoutinePermissions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BuiltinRoutinePermissions")
            .finish_non_exhaustive()
    }
}

impl BuiltinRoutinePermissions {
    #[must_use]
    pub fn new(catalog: CatalogReadView, current_role: RoleReference) -> Self {
        let definitions = &catalog.snapshot().definitions;
        Self::from_roles(
            RoleCatalogSnapshot {
                roles: definitions.roles.clone(),
                memberships: definitions.role_memberships.clone(),
                database: definitions.database_security.clone(),
            },
            definitions.builtin_routine_security.clone(),
            current_role,
        )
    }

    #[must_use]
    pub fn from_roles(
        roles: RoleCatalogSnapshot,
        overrides: RetainedValue<BuiltinRoutineSecurities>,
        current_role: RoleReference,
    ) -> Self {
        Self::try_unrestricted(&roles.roles, &current_role).unwrap_or_else(|| Self {
            restricted: Some(RestrictedAuthority {
                roles,
                overrides,
                current_role,
            }),
        })
    }

    #[must_use]
    pub fn capture(context: &CatalogContext<'_>) -> Self {
        context
            .catalog
            .builtin_routine_permissions(context.current_role())
    }

    #[must_use]
    pub fn unrestricted(&self) -> bool {
        self.restricted.is_none()
    }

    /// A superuser bypasses both bootstrap ACLs and grants in the retained catalog.
    #[must_use]
    pub fn try_unrestricted(roles: &RoleDefinitions, current_role: &RoleReference) -> Option<Self> {
        current_role
            .role_definition(roles)
            .is_some_and(|role| {
                role.attributes
                    .contains(&uqa_sql::ast::RoleAttribute::Superuser)
            })
            .then_some(Self { restricted: None })
    }

    pub fn require_analyzed_set_call(
        &self,
        name: &str,
        arguments: &[Option<uqa_sql::ColumnType>],
        window: bool,
    ) -> Result<(), SQLError> {
        self.require_set_call(name, arguments.len(), window, || Ok(arguments))
    }

    pub(crate) fn require_set_call<A: AsRef<[Option<uqa_sql::ColumnType>]>>(
        &self,
        name: &str,
        arity: usize,
        window: bool,
        argument_types: impl FnOnce() -> Result<A, SQLError>,
    ) -> Result<(), SQLError> {
        let Some(authority) = &self.restricted else {
            return Ok(());
        };
        if let Some(routine) =
            uqa_sql::catalog::security::builtin_routines::selection::select_restricted_set_call(
                name,
                arity,
                window,
                |oid| {
                    uqa_sql::catalog::security::builtin_routines::execute_acl(
                        oid,
                        &authority.overrides,
                    )
                    .is_some()
                },
                argument_types,
            )?
        {
            self.require_selected(routine)?;
        }
        Ok(())
    }

    fn require_selected(&self, routine: BuiltinRoutineIdentity) -> Result<(), SQLError> {
        self.require_selected_with_control(
            routine,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
    }
}

impl BuiltinRoutineExecution for BuiltinRoutinePermissions {
    fn require_execute(&self, binding: &FunctionBinding) -> Result<(), SQLError> {
        self.require_with_control(
            binding,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
    }

    fn require_execute_with_control(
        &self,
        binding: &FunctionBinding,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        self.require_with_control(binding, control)
    }
}

#[cfg(test)]
mod tests;
