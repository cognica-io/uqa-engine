//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compose routine invocation with the active interpreter, catalog, and retained session state.
use crate::{Engine, SQLTableFunctionResult};
use uqa_core::Value;
use uqa_execution::routines::{
    invocation::{
        self,
        context::{
            AnonymousBlockContext, RoutineInvocationContext, RoutineInvocationSession,
            RoutineInvocationState,
        },
    },
    TriggerRoutineContext,
};
use uqa_sql::catalog::languages::RoutineLanguage;
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::{
    ast::FunctionBinding,
    routines::{resolution::RoutineOverloadContext, SQLUserFunction},
    SQLError,
};
impl RoutineInvocationState for crate::roles::RoutineSessionStateGuard<'_> {
    fn finish(&mut self) {
        self.finish();
    }
}
impl RoutineInvocationSession for Engine {
    fn database_identity(&self) -> Result<uqa_core::catalog_identity::DatabaseId, SQLError> {
        use uqa_storage::StorageTransactionModel;
        let Some(backend) = self.storage.backend.as_deref() else {
            return self
                .storage
                .memory_database_id()
                .map_err(|error| SQLError::Internal(error.to_string()));
        };
        match backend.transaction_model() {
            StorageTransactionModel::VersionedConcurrent { database } => Ok(database),
            StorageTransactionModel::ProviderSerialized => Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: "storage provider has no database incarnation for extension types".into(),
            }),
        }
    }
    fn function_statistics(
        &self,
    ) -> Option<(
        uqa_execution::cumulative::StatisticsView<'_>,
        uqa_sql::semantics::parameters::statistics::FunctionTracking,
    )> {
        use uqa_sql::semantics::parameters::statistics::FunctionTracking;
        let tracking = self.session.function_tracking();
        (tracking != FunctionTracking::None).then(|| {
            (
                self.session.statistics_view(&self.statistics.cumulative),
                tracking,
            )
        })
    }

    fn plpgsql_body(
        &self,
        function: &SQLUserFunction,
        definition: &uqa_sql::ast::CreateFunction,
        call: uqa_execution::routines::invocation::context::PLpgSQLCall,
    ) -> Result<uqa_sql::routines::SharedRoutineBody, SQLError> {
        let owner = uqa_sql::plan::ExecutablePlanOptimizer::planning_control(self)?;
        self.session.routine_bodies.plpgsql_body(
            function,
            definition,
            call,
            &owner.control(),
            |definition| {
                uqa_execution::routines::invocation::bodies::compile_session_body(
                    self,
                    &self.routine_definition_context().compilation.analysis,
                    definition,
                )
            },
        )
    }
    fn depth_limit(&self) -> usize {
        self.sql_function_depth_limit()
    }
    fn state_guard(
        &self,
        configured: bool,
        security_definer: bool,
    ) -> Box<dyn RoutineInvocationState + '_> {
        Box::new(self.routine_invocation_state_guard(configured, security_definer))
    }
    fn set_current_user(&self, user: uqa_core::catalog_role::RoleIdentity) -> Result<(), SQLError> {
        let RoleReference::Bound(role) =
            RoleReference::from_identity(user, &self.durable.roles.read())?
        else {
            unreachable!("identity lookup returns a bound role")
        };
        self.session.state.write().authorization.set_effective(role);
        Ok(())
    }
    fn set_configured_parameter(&self, name: &str, value: &str) -> Result<(), SQLError> {
        Engine::set_configured_parameter(self, name, value)
    }
    fn plpgsql_variable_conflict(&self) -> uqa_sql::plpgsql::VariableConflict {
        self.load_language(&RoutineLanguage::PLpgSQL);
        uqa_sql::plpgsql::VariableConflict::from_name(
            &self.session.setting("plpgsql.variable_conflict"),
        )
        .unwrap_or_default()
    }
}
impl Engine {
    pub(crate) fn routine_invocation_context(&self) -> RoutineInvocationContext<'_> {
        RoutineInvocationContext {
            input_collation: None,
            packages: &self.extensions.packages,
            runtime: self.routine_execution_context(),
            session: self,
            lookup: self,
            overloads: RoutineOverloadContext { catalog: self },
            types: self,
            authority: self,
        }
    }
    pub(crate) fn anonymous_block_context(&self) -> AnonymousBlockContext<'_> {
        AnonymousBlockContext {
            runtime: self.routine_execution_context(),
            session: self,
            types: self,
            parsers: self,
        }
    }
}
type AnonymousRecordDefinition<'a> = (&'a [String], &'a [String]);
pub(crate) fn call_user_scalar_function(
    engine: &Engine,
    name: &str,
    args: &[(Option<String>, Value)],
) -> Option<Result<Value, SQLError>> {
    invocation::call_user_scalar_function(&engine.routine_invocation_context(), name, args)
}
pub(crate) fn call_bound_user_scalar_function(
    engine: &Engine,
    binding: &FunctionBinding,
    args: &[(Option<String>, Value)],
) -> Option<Result<Value, SQLError>> {
    invocation::call_bound_user_scalar_function(&engine.routine_invocation_context(), binding, args)
}
pub(crate) fn resolved_user_function_returns_set(
    engine: &Engine,
    name: &str,
    args: &[(Option<String>, Value)],
) -> Option<Result<bool, SQLError>> {
    invocation::resolved_user_function_returns_set(&engine.routine_invocation_context(), name, args)
}
pub(crate) fn resolved_bound_user_function_returns_set(
    engine: &Engine,
    binding: &FunctionBinding,
    args: &[(Option<String>, Value)],
) -> Option<Result<bool, SQLError>> {
    invocation::resolved_bound_user_function_returns_set(
        &engine.routine_invocation_context(),
        binding,
        args,
    )
}
pub(crate) fn call_user_table_function(
    engine: &Engine,
    name: &str,
    args: &[(Option<String>, Value)],
    record_definition: Option<AnonymousRecordDefinition<'_>>,
) -> Option<Result<SQLTableFunctionResult, SQLError>> {
    invocation::call_user_table_function(
        &engine.routine_invocation_context(),
        name,
        args,
        record_definition,
    )
}
pub(crate) fn call_bound_user_table_function(
    engine: &Engine,
    binding: &FunctionBinding,
    args: &[(Option<String>, Value)],
    record_definition: Option<AnonymousRecordDefinition<'_>>,
) -> Option<Result<SQLTableFunctionResult, SQLError>> {
    invocation::call_bound_user_table_function(
        &engine.routine_invocation_context(),
        binding,
        args,
        record_definition,
    )
}
pub(crate) fn execute_trigger_routine_with_tuple(
    engine: &Engine,
    function: &SQLUserFunction,
    context: &TriggerRoutineContext,
) -> Result<uqa_execution::routines::TriggerResult, SQLError> {
    invocation::execute_trigger_routine_with_tuple(
        &engine.routine_invocation_context(),
        function,
        context,
    )
}
