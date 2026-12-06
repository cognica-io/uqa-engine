//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Check the execution authority of the routine selected by the statement.

use crate::{
    catalog::security::builtin_routines::execution::BuiltinRoutinePermissions,
    query::{sources::SourceContext, CTEScope},
};
use uqa_sql::{catalog::security::builtin_routines::BuiltinRoutineExecution, SQLError};

pub use crate::query::initialization::query;

pub(crate) fn required_checks(
    context: &crate::catalog::context::CatalogContext<'_>,
) -> Option<BuiltinRoutinePermissions> {
    let role = context.current_role();
    let check_user_routines = context.catalog.sql_routines_require_execute_checks(&role);
    let permissions = context.catalog.builtin_routine_permissions(role);
    (check_user_routines || !permissions.unrestricted()).then_some(permissions)
}

pub(in crate::query) fn require_call<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    permissions: &BuiltinRoutinePermissions,
    binding: &uqa_sql::ast::FunctionBinding,
    scope: &CTEScope<S>,
) -> Result<(), SQLError> {
    if binding.builtin {
        return permissions.require_execute(binding);
    }
    let resources = context.ctes.production_resources()?;
    if let Some(routine) = uqa_sql::routines::selected_bound_function_with_control(
        context.catalog.routines,
        binding,
        &resources.control(),
    )? {
        context
            .relational
            .expression_scope(scope)?
            .require_user_function_execute(&routine)?;
    }
    Ok(())
}
