//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL function volatility and expression rewrite safety over catalog metadata.
//!
//! Volatility is a semantic property, not merely an optimizer hint.  A
//! `VOLATILE` call may not be duplicated, elided, moved to a different join
//! level, or hidden behind a statement-local view cache.  Keep the decision in
//! one place so the view, CTE, predicate-pushdown, column-pruning, and `DPccp`
//! paths cannot drift apart.

use crate::ast::{FunctionBinding, FunctionVolatility};
use crate::plan::{QueryBlockPlan, QueryPlan, UnifiedPlan};
use crate::SQLError;
use crate::ScalarExpr;

mod production;
pub use production::{
    builtin_function_volatility_with_control, copy_default_needs_visible_inserts,
    expr_contains_volatile_function_with_control, function_volatility_with_binding_and_control,
    plan_ref_contains_volatile_function_with_control,
    query_contains_volatile_function_with_control, scalar_calls_are_volatile_with_control,
    scalar_in_scope_contains_volatile_function_with_control,
    select_contains_volatile_function_with_control,
    unified_plan_contains_volatile_function_with_control,
};

/// Metadata needed to classify SQL expressions without invoking a routine or reading a row.
pub trait VolatilityCatalog {
    fn host_function_volatility(&self, name: &str) -> Option<FunctionVolatility>;
    fn routine_volatilities(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
    ) -> Option<Vec<FunctionVolatility>>;
    /// Aggregate an external catalog's completed metadata; native registries override this with a borrowed fold.
    fn routine_volatility_with_control(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<FunctionVolatility>, SQLError> {
        control.check()?;
        let result = self
            .routine_volatilities(name, binding)
            .as_deref()
            .map(production::strongest);
        control.check()?;
        Ok(result)
    }
    fn view_query(&self, name: &str) -> Result<Option<QueryPlan>, SQLError>;

    /// Lend the selected view plan for one read. Catalogs retaining immutable definitions can override this adapter without constructing an owned plan.
    fn with_view_query(
        &self,
        name: &str,
        read: &mut dyn FnMut(&QueryPlan) -> Result<bool, SQLError>,
    ) -> Result<Option<bool>, SQLError> {
        self.view_query(name)?.as_ref().map(read).transpose()
    }

    /// Read a retained native view under the current production scope. The external default keeps its existing callback boundary; native borrowed overrides do not construct a query copy.
    fn with_view_query_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
        read: &mut dyn FnMut(&QueryPlan) -> Result<bool, SQLError>,
    ) -> Result<Option<bool>, SQLError> {
        control.check()?;
        let result = self.with_view_query(name, &mut |query| {
            control.check()?;
            read(query)
        })?;
        control.check()?;
        Ok(result)
    }
}

/// Builtin classifications for standalone planners without session routines or catalog views.
pub(super) struct BuiltinVolatilityCatalog;
impl VolatilityCatalog for BuiltinVolatilityCatalog {
    fn host_function_volatility(&self, _: &str) -> Option<FunctionVolatility> {
        None
    }
    fn routine_volatilities(
        &self,
        _: &str,
        _: Option<&FunctionBinding>,
    ) -> Option<Vec<FunctionVolatility>> {
        None
    }
    fn view_query(&self, _: &str) -> Result<Option<QueryPlan>, SQLError> {
        Ok(None)
    }
}

/// Resolve the volatility of the implementation that can run for `name`.
///
/// Rust extension callbacks default to `VOLATILE`, while registrations with
/// explicit options use their declared volatility. SQL routine overloads are
/// combined conservatively: a name is only non-volatile when every overload
/// registered under it is non-volatile. This remains correct before runtime
/// argument coercion selects a particular overload.
pub fn function_volatility(
    catalog: &dyn VolatilityCatalog,
    name: &str,
    argument_count: usize,
) -> FunctionVolatility {
    function_volatility_with_binding(catalog, name, None, argument_count)
}

pub fn function_binding_is_volatile(
    catalog: &dyn VolatilityCatalog,
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_count: usize,
) -> bool {
    function_volatility_with_binding(catalog, name, binding, argument_count)
        == FunctionVolatility::Volatile
}

fn is_intrinsic_scalar_syntax(binding: Option<&FunctionBinding>) -> bool {
    binding
        .and_then(|binding| binding.dispatch)
        .is_some_and(crate::ast::FunctionDispatch::is_concatenation)
        || matches!(
            binding.and_then(|binding| binding.dispatch),
            Some(
                crate::ast::FunctionDispatch::NumericOperator(_)
                    | crate::ast::FunctionDispatch::Pattern { .. }
                    | crate::ast::FunctionDispatch::PatternEscape { .. }
                    | crate::ast::FunctionDispatch::Collate { .. }
                    | crate::ast::FunctionDispatch::BooleanTest(_)
                    | crate::ast::FunctionDispatch::ArraySubscripts
                    | crate::ast::FunctionDispatch::ArraySlices
                    | crate::ast::FunctionDispatch::ArraySlicesWithBounds(_)
            )
        )
}

pub fn function_volatility_with_binding(
    catalog: &dyn VolatilityCatalog,
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_count: usize,
) -> FunctionVolatility {
    function_volatility_with_binding_and_control(
        catalog,
        name,
        binding,
        argument_count,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary routine volatility has no resource failure")
}

/// Classify an already selected built-in without consulting host or SQL routine registrations. Callers that have not resolved the routine must use the catalog-aware entry point instead.
pub fn builtin_function_volatility(
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_count: usize,
) -> FunctionVolatility {
    let identity = super::functions::lowercase_function_name(name);
    normalized_builtin_volatility(&identity, binding, argument_count)
}

fn normalized_builtin_volatility(
    identity: &str,
    binding: Option<&FunctionBinding>,
    argument_count: usize,
) -> FunctionVolatility {
    if let Some(operation) = binding
        .and_then(|binding| binding.dispatch)
        .and_then(crate::ast::FunctionDispatch::cast_operation)
    {
        return operation.volatility();
    }
    use crate::catalog::builtin_routines::{
        AGEFunction, JSONFunction, SessionFunction, SessionValue,
    };
    if let Some(function) = binding
        .filter(|b| b.builtin)
        .and_then(|b| AGEFunction::bound(b.builtin_oid))
    {
        return FunctionVolatility::from_catalog_code(function.entry().volatility)
            .expect("AGE procedure volatility");
    }
    if let Some(function) = JSONFunction::for_call(identity, binding) {
        return FunctionVolatility::from_catalog_code(function.entry.volatility)
            .expect("bootstrap JSON procedure volatility");
    }
    if let Some(entry) = SessionFunction::signature(identity, binding, argument_count)
        .map(|(_, entry)| entry)
        .or_else(|| SessionValue::signature(identity, binding).map(|(_, entry)| entry))
    {
        return FunctionVolatility::from_catalog_code(entry.volatility)
            .expect("session procedure volatility");
    }
    if let Some(function) = crate::catalog::builtin_routines::StandardFunction::for_call(
        identity,
        binding,
        argument_count,
    ) {
        return FunctionVolatility::from_catalog_code(function.entry.volatility)
            .expect("SQL procedure volatility");
    }
    if let Some(signature) = crate::catalog::builtin_routines::datetime::DateTimeSignature::for_call(
        identity,
        binding,
        argument_count,
    ) {
        return FunctionVolatility::from_catalog_code(signature.entry.volatility)
            .expect("bootstrap date and time volatility");
    }
    if let Some(entry) = crate::catalog::builtin_routines::ValueOutput::for_signature(
        identity,
        binding,
        argument_count,
    ) {
        return FunctionVolatility::from_catalog_code(entry.volatility)
            .expect("bootstrap procedure volatility");
    }
    if let Some(operation) =
        crate::catalog::builtin_routines::SequenceFunction::for_call(identity, binding)
    {
        let entry = operation.signatures().next().expect("sequence procedure");
        return FunctionVolatility::from_catalog_code(entry.volatility)
            .expect("bootstrap procedure volatility");
    }
    if let Some(entry) = crate::catalog::builtin_routines::CatalogScalar::signature(
        identity,
        binding,
        argument_count,
    ) {
        return FunctionVolatility::from_catalog_code(entry.volatility)
            .expect("bootstrap procedure volatility");
    }
    let backend = crate::catalog::builtin_routines::BackendFunction::for_call(identity, binding);
    if let Some(op) = backend {
        return FunctionVolatility::from_catalog_code(op.entry().volatility)
            .expect("bootstrap procedure volatility");
    }
    if let Some(observation) =
        crate::catalog::record_function::CatalogRecord::for_call(identity, binding)
    {
        return FunctionVolatility::from_catalog_code(observation.entry().volatility)
            .expect("bootstrap procedure volatility");
    }
    if let Some(crate::ast::FunctionDispatch::Concat { oid }) =
        binding.and_then(|binding| binding.dispatch)
    {
        return oid
            .and_then(crate::type_resolution::concatenation::selected)
            .map_or(FunctionVolatility::Stable, |operator| {
                FunctionVolatility::from_catalog_code(operator.procedure().volatility)
                    .expect("bootstrap procedure volatility")
            });
    }
    if is_intrinsic_scalar_syntax(binding) {
        return FunctionVolatility::Immutable;
    }
    let lower = super::functions::normalized_builtin_dispatch_name(identity);
    if builtin_is_volatile(lower, binding) {
        return FunctionVolatility::Volatile;
    }
    if builtin_is_stable(lower) || builtin_overload_is_stable(lower, binding, argument_count) {
        FunctionVolatility::Stable
    } else {
        FunctionVolatility::Immutable
    }
}

fn builtin_is_stable(lower: &str) -> bool {
    // UQA retrieval/graph functions not listed above read the statement's
    // catalog snapshot.  Session/catalog introspection functions have the same
    // statement-stable contract.  All remaining built-ins are value-pure.
    crate::registry::is_registered(lower)
        || crate::catalog::security::privilege_inquiries::ObjectPrivilegeFunction::named(lower)
            .is_some()
        || matches!(
            lower,
            "concat"
                | "concat_ws"
                | "format"
                | "pg_typeof"
                | "pg_collation_for"
                | "typeof"
                | "to_char"
                | "to_number"
                | "current_date"
                | "current_time"
                | "current_timestamp"
                | "localtime"
                | "localtimestamp"
                | "pg_listening_channels"
                | "current_catalog"
                | "list_analyzers"
                | "fts_index_stats"
                | "pg_char_to_encoding"
                | "pg_encoding_to_char"
                // The enum support functions that read a type's label list see labels added later in the transaction.
                | "enum_first"
                | "enum_last"
                | "enum_range"
        )
}

fn builtin_overload_is_stable(
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_count: usize,
) -> bool {
    (name == "ts_token_type"
        && binding.is_none_or(|binding| binding.argument_types.as_slice() != ["oid"]))
        || (matches!(name, "date_part" | "extract" | "date_trunc")
            && argument_count == 2
            && binding.is_none_or(|binding| {
                binding
                    .argument_types
                    .iter()
                    .any(|ty| matches!(ty.as_str(), "timestamptz" | "timestamp with time zone"))
            }))
}

// These built-ins mutate catalog/session state or derive a fresh value on every evaluation.
fn builtin_is_volatile(name: &str, binding: Option<&FunctionBinding>) -> bool {
    super::functions::NativeFunctionEffect::resolve(name, binding).is_some()
        || matches!(
            crate::catalog::builtin_routines::ArrayResult::for_call(name, binding),
            Some(crate::catalog::builtin_routines::ArrayResult::Sample)
        )
        || matches!(
            name,
            "set_config"
            | "pg_sleep"
            | "pg_sleep_for"
            | "pg_sleep_until"
            | "clock_timestamp"
            | "timeofday"
            | "gen_random_uuid"
            | "uuidv4"
            | "uuidv7"
            | "graph_exists"
            // Retrieval calibration learns and persists parameters on a
            // cache miss; it therefore is not a read-only scalar operation.
            | "bayesian_match"
            | "bayesian_match_with_prior"
            | "fts_match"
            | "multi_field_match"
        )
}

pub fn expr_contains_volatile_function(catalog: &dyn VolatilityCatalog, expr: &ScalarExpr) -> bool {
    expr_contains_volatile_function_with(catalog, expr, true)
}

/// Inspect calls in this scalar expression only. The caller must inspect query-valued children through their owning arena before moving or duplicating an expression.
pub fn scalar_calls_are_volatile(catalog: &dyn VolatilityCatalog, expr: &ScalarExpr) -> bool {
    expr_contains_volatile_function_with(catalog, expr, false)
}

/// Query-level walks inspect a block's subquery plans themselves, so their expression scan treats a subquery reference as opaque-but-inspected (`conservative_subqueries == false`) instead of assuming volatility.
fn expr_contains_volatile_function_with(
    catalog: &dyn VolatilityCatalog,
    expr: &ScalarExpr,
    conservative_subqueries: bool,
) -> bool {
    production::expression_contains_volatile_with_control(
        catalog,
        expr,
        conservative_subqueries,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary scalar volatility has no resource failure")
}

/// Inspect a scalar plan with its query arena instead of treating every subquery as an opaque volatile call.
pub fn expression_plan_contains_volatile_function(
    catalog: &dyn VolatilityCatalog,
    plan: &crate::plan::ExpressionPlan,
) -> Result<bool, SQLError> {
    scalar_with_subqueries_contains_volatile_function(catalog, &plan.scalar, &plan.subqueries)
}

/// Inspect a borrowed expression and only the query children it references in its owning arena. Other projections may share that arena without contributing effects to this expression.
pub fn scalar_with_subqueries_contains_volatile_function(
    catalog: &dyn VolatilityCatalog,
    scalar: &ScalarExpr,
    subqueries: &[QueryPlan],
) -> Result<bool, SQLError> {
    scalar_in_scope_contains_volatile_function(catalog, scalar, subqueries, &|_| false)
}

/// Inspect an expression's referenced subqueries under its enclosing CTE namespace. Those external producers are owned and evaluated by their defining query, not by this scalar expression.
pub fn scalar_in_scope_contains_volatile_function(
    catalog: &dyn VolatilityCatalog,
    scalar: &ScalarExpr,
    subqueries: &[QueryPlan],
    visible_ctes: &dyn Fn(&str) -> bool,
) -> Result<bool, SQLError> {
    scalar_in_scope_contains_volatile_function_with_control(
        catalog,
        scalar,
        subqueries,
        visible_ctes,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

/// The block's own subquery plans are inspected separately by the query-level walk, so subquery references here are not conservatively volatile.
pub fn select_contains_volatile_function(
    catalog: &dyn VolatilityCatalog,
    block: &QueryBlockPlan,
) -> bool {
    select_contains_volatile_function_with_control(
        catalog,
        block,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary block volatility")
}

/// Inspect a complete query, including transitive view dependencies.
pub fn query_contains_volatile_function(
    catalog: &dyn VolatilityCatalog,
    plan: &QueryPlan,
) -> Result<bool, SQLError> {
    query_contains_volatile_function_with_control(
        catalog,
        plan,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

/// Whether scalar optimizer rewrites or `DPccp` join enumeration must preserve volatile call scheduling. Borrow the plan and its expression roots; inspecting constants must not copy their retained payloads or allocate command child lists.
pub fn unified_plan_contains_volatile_function(
    catalog: &dyn VolatilityCatalog,
    plan: &UnifiedPlan,
) -> bool {
    unified_plan_contains_volatile_function_with_control(
        catalog,
        plan,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary statement volatility")
}

#[cfg(test)]
mod tests;
