//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Declared function and scalar-subquery type resolution for a scoped query block.

use super::ScopedEngineHook;
use uqa_execution::{BuiltinFunctionOverload, FunctionTypeResolver, ResolvedFunctionOverload};
use uqa_sql::ast::{ColumnType, FunctionBinding};
use uqa_sql::{SQLError, SQLParam};

impl FunctionTypeResolver for ScopedEngineHook<'_> {
    fn require_namespace_usage_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        self.catalog_context()
            .require_namespace_usage_with_control(name, control)
    }

    fn multirange_member_type_with_control(
        &self,
        ty: &ColumnType,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
        let catalog = uqa_sql::expr::EngineValueCatalog(self);
        uqa_sql::expr::RangeValueDescriptor::multirange_member_type_with_control(
            ty, &catalog, control,
        )
    }
    fn resolve_collation_name_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<u32>, SQLError> {
        uqa_execution::catalog::projection::resolve_expression_collation_oid_with_control(
            &self.catalog_context(),
            name,
            control,
        )
        .map(Some)
    }
    fn is_scalar_function_binding_with_control(
        &self,
        binding: &uqa_sql::ast::FunctionBinding,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        self.engine
            .is_scalar_function_binding_with_control(binding, control)
    }

    fn format_type_name_with_control(
        &self,
        ty: &ColumnType,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<String>, SQLError> {
        uqa_execution::catalog::projection::format_type_name_with_control(
            &self.catalog_context(),
            ty,
            control,
        )
    }

    fn resolve_type_name_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
        control.check()?;
        let catalog = self.ctes.catalog_read_view()?;
        uqa_execution::catalog::projection::resolve_catalog_column_type_name_with_control(
            &uqa_execution::catalog::context::CatalogContext {
                catalog: &catalog,
                ..self.engine.catalog_execution()
            },
            name,
            control,
        )
        .map(Some)
    }

    fn resolve_function_type_with_control(
        &self,
        name: &str,
        binding: Option<&uqa_sql::ast::FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<uqa_sql::ColumnType>],
        explicit_variadic: bool,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::ColumnType>>, SQLError> {
        self.engine.resolve_function_type_with_control(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
            control,
        )
    }

    fn resolve_function_overload_with_control(
        &self,
        name: &str,
        binding: Option<&uqa_sql::ast::FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<uqa_sql::ColumnType>],
        explicit_variadic: bool,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<ResolvedFunctionOverload>>, SQLError> {
        self.engine.resolve_function_overload_with_control(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
            control,
        )
    }

    fn resolve_function_overload_with_builtins_and_control(
        &self,
        name: &str,
        binding: Option<&uqa_sql::ast::FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<uqa_sql::ColumnType>],
        explicit_variadic: bool,
        builtins: &[uqa_sql::BuiltinFunctionOverload],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<ResolvedFunctionOverload>>, SQLError> {
        self.engine
            .resolve_function_overload_with_builtins_and_control(
                name,
                binding,
                argument_names,
                argument_types,
                explicit_variadic,
                builtins,
                control,
            )
    }

    fn format_type_name(&self, ty: &ColumnType) -> Result<String, SQLError> {
        uqa_execution::catalog::projection::format_type_name(&self.catalog_context(), ty)
    }

    fn has_untyped_function_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        self.runtime
            .has_untyped_expression_callback_with_control(name, control)
    }

    fn has_untyped_function(&self, name: &str) -> bool {
        self.engine.has_untyped_function(name)
    }

    fn resolve_collation_name(&self, name: &str) -> Result<Option<u32>, SQLError> {
        uqa_execution::catalog::projection::resolve_expression_collation_oid(
            &self.catalog_context(),
            name,
        )
        .map(Some)
    }

    fn resolve_type_name(&self, name: &str) -> Result<Option<ColumnType>, SQLError> {
        let catalog = self.ctes.catalog_read_view()?;
        uqa_execution::catalog::projection::resolve_catalog_column_type_name(
            &uqa_execution::catalog::context::CatalogContext {
                catalog: &catalog,
                ..self.engine.catalog_execution()
            },
            name,
        )
        .map(Some)
    }

    fn enum_labels(&self) -> Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog> {
        Some(self.engine)
    }

    fn catalog_input_functions(&self) -> Option<&dyn uqa_sql::expr::CatalogInputFunctions> {
        Some(self)
    }

    fn composite_types(&self) -> Option<&dyn uqa_sql::expr::composites::CompositeTypeCatalog> {
        Some(self)
    }

    fn require_type_usage(&self, ty: &ColumnType) -> Result<(), SQLError> {
        uqa_execution::catalog::security::type_inquiry::require_type_usage(
            &self.catalog_context(),
            ty,
        )
    }

    fn resolve_function_type(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<ColumnType>],
        explicit_variadic: bool,
    ) -> Result<Option<ColumnType>, SQLError> {
        self.engine.resolve_function_type(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
        )
    }

    fn resolve_function_overload(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<ColumnType>],
        explicit_variadic: bool,
    ) -> Result<Option<ResolvedFunctionOverload>, SQLError> {
        self.engine.resolve_function_overload(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
        )
    }

    fn is_scalar_function_binding(&self, binding: &FunctionBinding) -> Result<bool, SQLError> {
        self.engine.is_scalar_function_binding(binding)
    }

    fn resolve_function_overload_with_builtins(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<ColumnType>],
        explicit_variadic: bool,
        builtins: &[BuiltinFunctionOverload],
    ) -> Result<Option<ResolvedFunctionOverload>, SQLError> {
        self.engine.resolve_function_overload_with_builtins(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
            builtins,
        )
    }

    fn resolve_scalar_subquery_type(
        &self,
        subquery: uqa_execution::SubqueryId,
        outer_schema: &uqa_execution::RowSchema,
        params: &[SQLParam],
    ) -> Result<Option<ColumnType>, SQLError> {
        uqa_execution::query::binding::resolve_scalar_subquery_type(
            self.engine,
            subquery,
            outer_schema,
            params,
            &self.ctes,
        )
    }
}
