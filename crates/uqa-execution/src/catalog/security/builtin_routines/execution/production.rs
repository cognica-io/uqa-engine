//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Planning authority owns its wrapper and observes retained ACL inputs through admitted lookup work.

use super::{BuiltinRoutineExecution, BuiltinRoutineIdentity, BuiltinRoutinePermissions};
use crate::catalog::context::CatalogContext;
use std::sync::Arc;
use uqa_core::memory::{Produced, ProductionControl};
use uqa_sql::{
    ast::FunctionBinding,
    catalog::{roles::memberships::role_inherits_with_control, security::object_acl},
    SQLError,
};

#[derive(Debug)]
struct ControlledPermissions(Produced<BuiltinRoutinePermissions>);

impl BuiltinRoutinePermissions {
    pub fn shared_with_control(
        context: &CatalogContext<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<Arc<dyn BuiltinRoutineExecution>, SQLError> {
        let memory = control.reserve(size_of::<ControlledPermissions>())?;
        let permissions = control.finish(Self::capture(context), memory)?;
        Ok(Arc::new(ControlledPermissions(permissions)))
    }

    pub(crate) fn require_selected_with_control(
        &self,
        routine: BuiltinRoutineIdentity,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let Some(authority) = &self.restricted else {
            return Ok(());
        };
        let acl = uqa_sql::catalog::security::builtin_routines::execute_acl(
            routine.oid,
            &authority.overrides,
        );
        if acl.is_none() {
            return Ok(());
        }
        let allowed = object_acl::try_privilege_allowed(
            &uqa_core::catalog_role::RoleIdentity::BOOTSTRAP,
            acl,
            false,
            false,
            |role| {
                role_inherits_with_control(
                    &authority.roles.roles,
                    &authority.roles,
                    &authority.current_role,
                    role,
                    control,
                )
            },
        )?;
        if allowed {
            return Ok(());
        }
        let kind = if routine.kind == 'a' {
            "aggregate"
        } else {
            "function"
        };
        let (message, _memory) = control
            .format(format_args!(
                "permission denied for {kind} {}",
                routine.name,
            ))?
            .into_parts();
        Err(SQLError::Routine {
            sqlstate: "42501".into(),
            message,
        })
    }

    pub(super) fn require_with_control(
        &self,
        binding: &FunctionBinding,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        if self.restricted.is_none()
            || !binding.builtin
            || binding.object_id.is_some()
            || binding.resolution_error.is_some()
        {
            return Ok(());
        }
        if let Some(routine) = binding
            .builtin_oid
            .and_then(|oid| uqa_sql::catalog::builtin_routines::builtin_routine_identity(oid.get()))
        {
            self.require_selected_with_control(routine, control)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

impl BuiltinRoutineExecution for ControlledPermissions {
    fn require_execute(&self, binding: &FunctionBinding) -> Result<(), SQLError> {
        self.0.require_execute(binding)
    }

    fn require_execute_with_control(
        &self,
        binding: &FunctionBinding,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        self.0.require_with_control(binding, control)
    }
}
