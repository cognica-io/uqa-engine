//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Adapter from the stable SQL expression hook to engine-owned capabilities.

use uqa_core::Value;
use uqa_sql::SQLError;

use super::Engine;

impl uqa_sql::expr::EngineHook for Engine {
    fn construct_range(
        &self,
        oid: u32,
        bounds: uqa_sql::expr::RangeBoundsInput,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
        uqa_execution::catalog::range_type::input::construct_range(
            &self.range_input_context(&self.catalog_read_view(), self),
            oid,
            bounds,
            control,
        )
    }

    fn range_arithmetic(
        &self,
        operation: uqa_sql::expr::RangeArithmetic,
        operands: uqa_sql::expr::DeclaredRangeOperands,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
        uqa_execution::catalog::range_type::input::range_arithmetic(
            &self.range_input_context(&self.catalog_read_view(), self),
            operation,
            operands,
            control,
        )
    }

    fn cast_range_to_multirange(
        &self,
        source: u32,
        target: u32,
        value: &uqa_core::Value,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_core::Value>>, SQLError> {
        uqa_execution::routines::invocation::call_range_cast(
            &self.routine_invocation_context(),
            &self.catalog_read_view(),
            source,
            target,
            value,
            control,
        )
    }

    fn construct_multirange(
        &self,
        oid: u32,
        members: &[Value],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
        uqa_execution::catalog::range_type::input::construct_multirange(
            &self.range_input_context(&self.catalog_read_view(), self),
            oid,
            members,
            control,
        )
    }

    fn sql_notice(&self, notice: uqa_sql::SQLNotice) {
        self.push_sql_notice(notice);
    }

    fn read_base_input(
        &self,
        reference: &uqa_sql::ast::BaseTypeReference,
        text: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
        self.with_type_io(&self.catalog_read_view(), control, |io| {
            io.input(reference, text, control)
        })
    }

    fn receive_base_binary(
        &self,
        reference: &uqa_sql::ast::BaseTypeReference,
        bytes: &[u8],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
        self.with_type_io(&self.catalog_read_view(), control, |io| {
            io.receive(reference, bytes, control)
        })
    }

    fn read_range_input(
        &self,
        oid: u32,
        text: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
        uqa_execution::catalog::range_type::input::read_input(
            &self.range_input_context(&self.catalog_read_view(), self),
            oid,
            text,
            control,
        )
    }

    fn require_builtin_execute(
        &self,
        binding: &uqa_sql::ast::FunctionBinding,
    ) -> Result<(), SQLError> {
        use uqa_sql::catalog::security::builtin_routines::BuiltinRoutineExecution;
        uqa_execution::catalog::security::builtin_routines::execution::BuiltinRoutinePermissions::capture(
            &self.catalog_execution(),
        ).require_execute(binding)
    }

    fn require_builtin_execute_with_control(
        &self,
        binding: &uqa_sql::ast::FunctionBinding,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        use uqa_sql::catalog::security::builtin_routines::BuiltinRoutineExecution;
        control.check()?;
        uqa_execution::catalog::security::builtin_routines::execution::BuiltinRoutinePermissions::capture(
            &self.catalog_execution(),
        ).require_execute_with_control(binding, control)
    }

    fn stable_latest_xid(&self) -> Result<u32, uqa_sql::SQLError> {
        self.row_locks.stable_latest_xid(self.session_id)
    }

    fn transaction_timestamp_micros(&self) -> Option<i64> {
        Some(Engine::transaction_timestamp_micros(self))
    }

    fn statement_timestamp_micros(&self) -> Option<i64> {
        Some(Engine::statement_timestamp_micros(self))
    }

    fn resolve_oid_alias_input_with_control(
        &self,
        ty: &uqa_sql::ColumnType,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<i64>, SQLError> {
        uqa_execution::catalog::projection::resolve_oid_alias_input_with_control(
            &self.catalog_execution(),
            ty,
            name,
            control,
        )
    }

    fn resolve_regtype_input(&self, name: &str) -> Result<Option<i64>, SQLError> {
        uqa_execution::catalog::projection::resolve_regtype_oid(&self.catalog_execution(), name)?
            .map(Some)
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "42704".into(),
                message: format!("type \"{name}\" does not exist"),
            })
    }
    fn cast_domain(
        &self,
        value: &Value,
        source: Option<&str>,
        target: &uqa_sql::ast::ColumnType,
    ) -> Result<Option<Value>, SQLError> {
        uqa_sql::assignment::domain::cast_domain_value(self, value, source, target)
    }
    fn cast_domain_with_control(
        &self,
        value: &Value,
        source: Option<&str>,
        target: &uqa_sql::ColumnType,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<Value>>, SQLError> {
        uqa_sql::assignment::domain::cast_domain_value_with_control(
            self, value, source, target, control,
        )
    }
    fn resolve_type_name(
        &self,
        name: &str,
    ) -> std::result::Result<Option<uqa_sql::ast::ColumnType>, String> {
        Ok(
            uqa_execution::catalog::projection::resolve_catalog_column_type(
                &self.catalog_execution(),
                name,
            ),
        )
    }

    fn resolve_type_oid(&self, oid: u32) -> Result<Option<uqa_sql::ast::ColumnType>, String> {
        Ok(
            uqa_execution::catalog::projection::resolve_catalog_user_type_by_oid(
                &self.catalog_execution(),
                oid,
            ),
        )
    }

    fn resolve_type_name_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::ColumnType>>, SQLError> {
        uqa_execution::catalog::projection::resolve_catalog_column_type_with_control(
            &self.catalog_execution(),
            name,
            control,
        )
    }

    fn resolve_type_oid_with_control(
        &self,
        oid: u32,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::ColumnType>>, SQLError> {
        uqa_execution::catalog::projection::resolve_catalog_user_type_by_oid_with_control(
            &self.catalog_execution(),
            oid,
            control,
        )
    }

    fn type_oid_exists(&self, oid: u32) -> Result<bool, String> {
        uqa_execution::catalog::projection::type_oid_exists(&self.catalog_execution(), oid)
            .map_err(|error| error.to_string())
    }

    fn resolve_regclass_input(&self, name: &str) -> std::result::Result<Option<i64>, SQLError> {
        uqa_execution::catalog::projection::resolve_regclass_oid(&self.catalog_execution(), name)
    }

    fn resolve_regproc(&self, name: &str) -> std::result::Result<Option<i64>, SQLError> {
        uqa_execution::catalog::projection::resolve_regproc_input_oid(
            &self.catalog_execution(),
            name,
        )
        .map(Some)
    }

    fn resolve_regprocedure(&self, name: &str) -> std::result::Result<Option<i64>, String> {
        uqa_execution::catalog::projection::resolve_regprocedure_oid(
            &self.catalog_execution(),
            name,
        )
    }

    fn resolve_regprocedure_input(&self, name: &str) -> std::result::Result<Option<i64>, SQLError> {
        uqa_execution::catalog::projection::resolve_regprocedure_input_oid(
            &self.catalog_execution(),
            name,
        )
        .map(Some)
    }

    fn resolve_regrole(&self, name: &str) -> std::result::Result<Option<i64>, SQLError> {
        uqa_execution::catalog::projection::resolve_regrole_oid(&self.catalog_execution(), name)
    }

    fn resolve_regnamespace(&self, name: &str) -> std::result::Result<Option<i64>, SQLError> {
        uqa_execution::catalog::projection::resolve_regnamespace_oid(
            &self.catalog_execution(),
            name,
        )
    }

    fn resolve_regcollation(&self, name: &str) -> std::result::Result<Option<i64>, SQLError> {
        uqa_execution::catalog::projection::resolve_regcollation_oid(
            &self.catalog_execution(),
            name,
        )
    }

    fn resolve_regobject(
        &self,
        ty: &uqa_sql::ast::ColumnType,
        name: &str,
    ) -> std::result::Result<Option<i64>, SQLError> {
        uqa_execution::catalog::projection::resolve_regobject_oid(
            &self.catalog_execution(),
            ty,
            name,
        )
    }

    fn resolve_regtype_output(
        &self,
        ty: &uqa_sql::ast::ColumnType,
        oid: i64,
    ) -> std::result::Result<Option<String>, String> {
        uqa_execution::catalog::projection::resolve_regtype_output(
            &self.catalog_execution(),
            ty,
            oid,
        )
    }

    fn enum_labels(&self) -> Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog> {
        Some(self)
    }

    fn composite_types(&self) -> Option<&dyn uqa_sql::expr::composites::CompositeTypeCatalog> {
        Some(self)
    }

    fn nextval(&self, name: &str) -> std::result::Result<i64, SQLError> {
        self.nextval_sql(name)
    }

    fn currval(&self, name: &str) -> std::result::Result<i64, SQLError> {
        self.currval_sql(name)
    }

    fn lastval(&self) -> std::result::Result<i64, SQLError> {
        self.lastval_sql()
    }

    fn setval(
        &self,
        name: &str,
        value: i64,
        is_called: bool,
    ) -> std::result::Result<i64, SQLError> {
        self.setval_sql(name, value, is_called)
    }

    fn call_scalar_function(
        &self,
        name: &str,
        args: &[Value],
    ) -> Option<std::result::Result<Value, SQLError>> {
        self.call_registered_scalar_function(name, args)
    }

    fn call_age_lifecycle(
        &self,
        command: uqa_sql::semantics::graph_commands::AgeLifecycleCommand,
        args: &[Value],
    ) -> Result<Value, SQLError> {
        uqa_execution::query::graph_lifecycle::run_age_lifecycle(
            self,
            command,
            args,
            &mut |value| Ok(value.clone()),
        )
    }

    fn call_bound_builtin_function(
        &self,
        binding: &uqa_sql::ast::FunctionBinding,
        args: &[(Option<String>, Value)],
    ) -> Option<std::result::Result<Value, SQLError>> {
        uqa_execution::query::scalar_functions::call_bound_builtin(
            &self.scalar_function_context(),
            binding,
            args,
        )
    }

    fn has_scalar_functions(&self) -> bool {
        self.has_registered_scalar_functions()
    }

    fn call_bound_builtin_function_with_control(
        &self,
        binding: &uqa_sql::ast::FunctionBinding,
        args: &[(Option<String>, Value)],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Option<Result<uqa_core::memory::Produced<Value>, SQLError>> {
        uqa_execution::query::scalar_functions::call_bound_builtin_with_control(
            &self.scalar_function_context(),
            binding,
            args,
            control,
        )
    }

    fn current_schema(&self) -> std::result::Result<Option<String>, String> {
        self.current_schema_name_in_execution()
            .map_err(|error| error.to_string())
    }

    fn current_user(&self) -> std::result::Result<Option<String>, SQLError> {
        Ok(Some(
            self.current_role()
                .require_name(&self.durable.roles.read())?
                .to_owned(),
        ))
    }

    fn session_user(&self) -> std::result::Result<Option<String>, SQLError> {
        Ok(Some(
            self.session_role()
                .require_name(&self.durable.roles.read())?
                .to_owned(),
        ))
    }

    fn runtime_parameter(&self, name: &str) -> std::result::Result<Option<String>, SQLError> {
        Ok(self.session_execution_view().runtime_parameter(name))
    }

    fn temporal_interval_style(
        &self,
    ) -> std::result::Result<Option<uqa_core::TemporalIntervalStyle>, SQLError> {
        Ok(Some(self.session.interval_style()))
    }

    fn temporal_time_zone(
        &self,
    ) -> std::result::Result<Option<uqa_core::TemporalTimeZone>, SQLError> {
        Ok(Some(self.session.time_zone()))
    }

    fn sleep(&self, duration: std::time::Duration) -> std::result::Result<(), SQLError> {
        Ok(self.runtime.cancellation.sleep(duration)?)
    }

    fn set_runtime_parameter(
        &self,
        name: &str,
        value: Option<&str>,
        local: bool,
    ) -> std::result::Result<String, SQLError> {
        self.set_config(name, value, local)
    }

    fn current_schemas(
        &self,
        include_implicit: bool,
    ) -> std::result::Result<Option<Vec<String>>, String> {
        self.current_schema_names_in_execution(include_implicit)
            .map(Some)
            .map_err(|error| error.to_string())
    }

    fn random_value(&self) -> std::result::Result<Option<f64>, String> {
        Ok(Some(self.next_random_value()))
    }

    fn random_u64(&self) -> std::result::Result<Option<u64>, String> {
        Ok(Some(self.next_random_u64()))
    }

    fn set_random_seed(&self, seed: f64) -> std::result::Result<bool, String> {
        Engine::set_random_seed(self, seed)?;
        Ok(true)
    }

    fn call_user_function(
        &self,
        name: &str,
        args: &[(Option<String>, Value)],
    ) -> Option<std::result::Result<Value, SQLError>> {
        crate::capabilities::routine_invocation::call_user_scalar_function(self, name, args)
    }

    fn call_bound_user_function(
        &self,
        binding: &uqa_sql::ast::FunctionBinding,
        args: &[(Option<String>, Value)],
    ) -> Option<std::result::Result<Value, SQLError>> {
        crate::capabilities::routine_invocation::call_bound_user_scalar_function(
            self, binding, args,
        )
    }

    fn call_bound_user_function_with_control(
        &self,
        binding: &uqa_sql::ast::FunctionBinding,
        args: &[(Option<String>, Value)],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Option<Result<uqa_core::memory::Produced<Value>, SQLError>> {
        uqa_execution::routines::invocation::evaluate_bound_scalar_for_planning(
            &self.routine_invocation_context(),
            binding,
            args,
            control,
        )
    }
}
