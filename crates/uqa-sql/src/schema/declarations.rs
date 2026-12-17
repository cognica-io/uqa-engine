//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Declaration validation and binding for stored schema expressions.

use crate::{
    ast::{ColumnDef, FunctionVolatility},
    SQLError,
};
use crate::{expr::EngineHook, semantics::sets::SetFunctionCatalog};

/// Definition lookup and planner capability for stored schema expressions.
pub trait SchemaExpressionCatalog:
    EngineHook + SetFunctionCatalog + super::dependencies::oid_alias::OidAliasInput
{
    /// Analyze original stored syntax, then plan a copy to classify its remaining functions. The planner owns simplification; the returned catalog expression retains its dependencies.
    fn plan_schema_expression(
        &self,
        expression: &crate::ast::Expr,
        schema: &crate::RowSchema,
    ) -> Result<super::expressions::PlannedSchemaExpression, SQLError>;
    /// Select once during declaration and validate retained identities on rebuild.
    fn bind_index_class(
        &self,
        method: crate::catalog::access_methods::AccessMethod,
        ty: &crate::ColumnType,
        selection: crate::catalog::index::operator_classes::ClassSelection<'_>,
    ) -> Result<Option<u32>, SQLError> {
        crate::catalog::index::operator_families::declared::IndexSupport::default().bind_key_class(
            method,
            ty,
            selection,
            &crate::catalog::casts::Casts::default(),
            |_| {
                Err(SQLError::Internal(
                    "operator class lookup requires a namespace catalog".into(),
                ))
            },
            |_, name| Ok(crate::expr::quote_ident(name)),
        )
    }

    fn registered_runtime_function_volatility(&self, name: &str) -> Option<FunctionVolatility>;
    fn schema_expression_columns(&self, table: &str) -> Result<Option<Vec<ColumnDef>>, SQLError>;
}

/// Routine metadata and immutable namespace inputs for schema expression binding.
pub struct SchemaBindingContext<'a, 'q> {
    pub catalog: &'a dyn SchemaExpressionCatalog,
    pub binding: &'a crate::binding::context::BindingContext<'q>,
}
