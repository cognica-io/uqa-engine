//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluation context, row lookup, and engine-backed type resolution.

use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};

use crate::ast::{ColumnType, InternalColumnRef};
use crate::error::{Result, SQLError};
use crate::params::SQLParam;
use crate::result::ResultRow;

mod casting;
mod regtype;
pub(crate) use casting::evaluate_selected_cast;
pub use casting::{
    cast_value_with_numeric_resolution_with_control, cast_value_with_resolution_with_control,
    cast_value_with_scoped_resolution, cast_value_with_type_resolution,
    cast_value_with_type_resolution_with_control, coercion_type_name, read_catalog_array_input,
    read_catalog_input, read_catalog_input_with_control, read_postgres_text_with_control,
    CatalogCastScope, CatalogInputFunctions, RetainedCatalogCast, ScopedCastResult,
};
pub(crate) use casting::{convert_declared, execute_cast};
pub(crate) use casting::{requires_catalog_constant_input, requires_domain_array_input};
pub(crate) use regtype::format_regtype_value_with_catalog_and_control;
pub use regtype::{
    format_regtype_elements_with_control, format_regtype_value, format_regtype_value_with_control,
};

/// Engine-side hook that scalar function evaluation calls for stateful
/// sequence and user-defined functions. Query-valued expressions are not
/// accepted here: lowering assigns them physical query-plan slots executed by
/// `uqa-execution::ScalarSubqueryRunner`.
pub trait EngineHook {
    /// Retain a diagnostic reported by a type input or scalar operation without failing it.
    fn sql_notice(&self, _notice: crate::SQLNotice) {}

    /// Enforce EXECUTE on a selected built-in at an execution boundary. Catalog-free embedders have no mutable routine ACLs.
    fn require_builtin_execute(&self, _binding: &crate::ast::FunctionBinding) -> Result<()> {
        Ok(())
    }

    /// External hooks own their authorization callbacks; native hooks retain role traversal under the invoking control.
    fn require_builtin_execute_with_control(
        &self,
        binding: &crate::ast::FunctionBinding,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        control.check()?;
        self.require_builtin_execute(binding)?;
        Ok(control.check()?)
    }

    /// The outer transaction's first observation of its own XID or of the next unassigned XID.
    fn stable_latest_xid(&self) -> Result<u32> {
        Err(SQLError::Unsupported(
            "transaction IDs require a database session".into(),
        ))
    }

    /// Start of the current SQL transaction, in Unix microseconds.
    fn transaction_timestamp_micros(&self) -> Option<i64> {
        None
    }

    /// Start of the current frontend SQL message, in Unix microseconds.
    fn statement_timestamp_micros(&self) -> Option<i64> {
        None
    }

    fn nextval(&self, name: &str) -> Result<i64>;
    fn currval(&self, name: &str) -> Result<i64>;
    fn lastval(&self) -> Result<i64> {
        Err(SQLError::Unsupported(
            "lastval requires an engine hook implementation".into(),
        ))
    }
    fn setval(&self, name: &str, value: i64, is_called: bool) -> Result<i64>;

    fn call_scalar_function(&self, _name: &str, _args: &[Value]) -> Option<Result<Value>> {
        None
    }

    fn call_age_lifecycle(
        &self,
        _command: crate::semantics::graph_commands::AgeLifecycleCommand,
        _args: &[Value],
    ) -> Result<Value> {
        Err(SQLError::Unsupported(
            "AGE graph management requires a logical engine session".into(),
        ))
    }

    /// Invoke an engine-backed built-in after an exact catalog binding has
    /// selected it. Unlike `call_scalar_function`, this path is also available
    /// when dynamic dispatch is disabled, so runtime callbacks cannot override
    /// the stored built-in identity.
    fn call_bound_builtin_function(
        &self,
        _binding: &crate::ast::FunctionBinding,
        _args: &[(Option<String>, Value)],
    ) -> Option<Result<Value>> {
        None
    }

    /// Session-backed execution keeps its existing result lifetime. A planning caller receives a separately admitted copy; the execution buffer is never retroactively classified as planning storage.
    fn call_bound_builtin_function_with_control(
        &self,
        binding: &crate::ast::FunctionBinding,
        args: &[(Option<String>, Value)],
        control: &ProductionControl<'_>,
    ) -> Option<Result<Produced<Value>>> {
        if let Err(error) = control.check() {
            return Some(Err(error.into()));
        }
        self.call_bound_builtin_function(binding, args)
            .map(|result| {
                let value = result?;
                control.check()?;
                if control.budget().is_none() {
                    Ok(control.finish(value, None)?)
                } else {
                    Ok(control.copy_value(&value)?)
                }
            })
    }

    fn has_scalar_functions(&self) -> bool {
        true
    }

    /// Enum labels of the statement's catalog. Embedders without catalog enum types keep the default, so enum input and output fail as an unavailable type.
    fn enum_labels(&self) -> Option<&dyn super::enums::EnumLabelCatalog> {
        None
    }

    /// Composite type attributes of the statement's catalog. Embedders without catalog composite types keep the default, so composite input and coercion fail as an unavailable type.
    fn composite_types(&self) -> Option<&dyn super::composites::CompositeTypeCatalog> {
        None
    }

    /// Read text through the installed input procedure of a completed type.
    fn read_base_input(
        &self,
        _reference: &crate::ast::BaseTypeReference,
        _text: &str,
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        Err(super::shell_input_error())
    }

    /// Receive a `PostgreSQL` binary parameter through the installed
    /// receive procedure selected by its declared type.
    fn receive_base_binary(
        &self,
        _reference: &crate::ast::BaseTypeReference,
        _bytes: &[u8],
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        Err(super::shell_input_error())
    }

    /// Invoke the retained declaration's input and optional canonical support. Read-only value catalogs never execute these effects.
    fn read_range_input(
        &self,
        oid: u32,
        _text: &str,
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        Err(SQLError::Internal(format!(
            "cache lookup failed for range type {oid}"
        )))
    }

    /// Construct an admitted declared range with its selected canonical support, without repeating endpoint conversion.
    fn construct_range(
        &self,
        oid: u32,
        _bounds: super::RangeBoundsInput,
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        Err(SQLError::Internal(format!(
            "cache lookup failed for range type {oid}"
        )))
    }

    /// Evaluate a declared range operator using its statement-local comparison and canonical functions.
    fn range_arithmetic(
        &self,
        _operation: super::RangeArithmetic,
        operands: super::DeclaredRangeOperands,
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        Err(SQLError::Internal(format!(
            "cache lookup failed for range type {}",
            operands.range_oid()
        )))
    }

    /// Apply the explicit cast selected by the source and destination type OIDs. A missing cast lets SQL report its ordinary coercion diagnostic.
    fn cast_range_to_multirange(
        &self,
        _source: u32,
        _target: u32,
        _value: &Value,
        _control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Value>>> {
        Ok(None)
    }

    /// Normalize admitted members with the selected declaration's comparison and canonical support.
    fn construct_multirange(
        &self,
        oid: u32,
        _members: &[Value],
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        Err(SQLError::Internal(format!(
            "cache lookup failed for range type {oid}"
        )))
    }

    /// Certify stable descriptors for bound/schema-qualified type names. Live custom catalogs decline by default; conversion callbacks, settings and unqualified namespace resolution are never covered by this capability.
    fn catalog_cast_scope(&self) -> Option<&CatalogCastScope> {
        None
    }

    /// Resolve a catalog-owned SQL type name for casts evaluated with an engine context.
    fn resolve_type_name(&self, _name: &str) -> std::result::Result<Option<ColumnType>, String> {
        Ok(None)
    }

    /// Resolve an already admitted catalog type identity without name lookup or input privileges.
    fn resolve_type_oid(&self, _oid: u32) -> std::result::Result<Option<ColumnType>, String> {
        Ok(None)
    }

    /// External catalogs own legacy descriptor construction; native catalogs admit selected metadata before producing it.
    fn resolve_type_name_with_control(
        &self,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<ColumnType>>> {
        control.check()?;
        self.resolve_type_name(name)
            .map_err(SQLError::Internal)?
            .map(|ty| ty.retain_external_with_control(control).map_err(Into::into))
            .transpose()
    }

    fn resolve_type_oid_with_control(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<ColumnType>>> {
        control.check()?;
        self.resolve_type_oid(oid)
            .map_err(SQLError::Internal)?
            .map(|ty| ty.retain_external_with_control(control).map_err(Into::into))
            .transpose()
    }

    /// Observe whether a physical type OID remains in the current catalog, including types without a scalar value carrier.
    fn type_oid_exists(&self, oid: u32) -> std::result::Result<bool, String> {
        self.resolve_type_oid(oid).map(|ty| ty.is_some())
    }

    /// Apply catalog-owned domain conversion and constraints. A missing implementation leaves built-in catalog domains on their base-type conversion path.
    fn cast_domain(
        &self,
        _value: &Value,
        _source: Option<&str>,
        _target: &ColumnType,
    ) -> Result<Option<Value>> {
        Ok(None)
    }

    /// Apply domain input with the invoking value's allowance and cancellation owners. Native catalogs override this method so base conversion and checks retain that control; the default admits results returned by an external legacy adapter.
    fn cast_domain_with_control(
        &self,
        value: &Value,
        source: Option<&str>,
        target: &ColumnType,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Value>>> {
        control.check()?;
        self.cast_domain(value, source, target)?
            .map(|value| control.retain_external_value(value).map_err(SQLError::from))
            .transpose()
    }

    /// Read an OID alias through the invoking planning owner. Native catalogs implement selected lookup directly; external adapters keep their historical input hooks.
    fn resolve_oid_alias_input_with_control(
        &self,
        ty: &ColumnType,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<i64>> {
        control.check()?;
        let result = match ty {
            ColumnType::Regclass => self.resolve_regclass_input(name),
            ColumnType::Regtype => self.resolve_regtype_input(name),
            ColumnType::Regproc => self.resolve_regproc(name),
            ColumnType::Regprocedure => self.resolve_regprocedure_input(name),
            ColumnType::Regoper
            | ColumnType::Regoperator
            | ColumnType::Regconfig
            | ColumnType::Regdictionary => self.resolve_regobject(ty, name),
            ColumnType::Regnamespace => self.resolve_regnamespace(name),
            ColumnType::Regcollation => self.resolve_regcollation(name),
            ColumnType::Regrole => self.resolve_regrole(name),
            _ => Err(SQLError::Internal(
                "expected an OID alias input type".into(),
            )),
        }?;
        control.check()?;
        Ok(result)
    }

    /// Resolve a regtype cast to its OID carrier when a complete type catalog is available.
    fn resolve_regtype_input(&self, _name: &str) -> Result<Option<i64>> {
        Ok(None)
    }

    /// Resolve a relation name to the OID carrier used by `regclass`.
    fn resolve_regclass(&self, _name: &str) -> std::result::Result<Option<i64>, String> {
        Ok(None)
    }

    /// Resolve `regclass` input while preserving typed SQL errors. Embedders that implement the historical string-error hook retain its previous behavior; engines with catalog privilege checks override this method directly.
    fn resolve_regclass_input(&self, name: &str) -> Result<Option<i64>> {
        self.resolve_regclass(name).map_err(SQLError::Internal)
    }

    /// Resolve a routine name that must name exactly one routine, as `regproc` input does.
    fn resolve_regproc(&self, _name: &str) -> Result<Option<i64>> {
        Ok(None)
    }

    /// Resolve an exact routine signature to the OID carrier used by `regprocedure`.
    fn resolve_regprocedure(&self, _name: &str) -> std::result::Result<Option<i64>, String> {
        Ok(None)
    }

    /// Resolve `regprocedure` input while preserving the typed errors `regprocedurein` reports. Embedders that implement only the historical lookup hook keep its behavior.
    fn resolve_regprocedure_input(&self, name: &str) -> Result<Option<i64>> {
        self.resolve_regprocedure(name).map_err(SQLError::Internal)
    }

    /// Resolve a `regrole` input while preserving hard input errors for direct casts.
    fn resolve_regrole(&self, _name: &str) -> Result<Option<i64>> {
        Ok(None)
    }

    /// Resolve a `regnamespace` input while preserving hard input errors for direct casts.
    fn resolve_regnamespace(&self, name: &str) -> Result<Option<i64>> {
        self.resolve_regobject(&ColumnType::Regnamespace, name)
    }

    /// Resolve `regcollation` input with the direct input function's diagnostics.
    fn resolve_regcollation(&self, name: &str) -> Result<Option<i64>> {
        self.resolve_regobject(&ColumnType::Regcollation, name)
    }

    /// Resolve the text argument of one `PostgreSQL` `to_reg*` lookup function. The engine override owns catalog visibility and the lookup function's NULL-versus-error boundary; the default preserves the two historical hooks for embedders that only implement `regclass` or `regprocedure`.
    fn resolve_regobject(&self, ty: &ColumnType, name: &str) -> Result<Option<i64>> {
        match ty {
            ColumnType::Regclass => self.resolve_regclass_input(name),
            ColumnType::Regprocedure => self.resolve_regprocedure(name).map_err(SQLError::Internal),
            ColumnType::Regrole => self.resolve_regrole(name),
            ColumnType::Regproc
            | ColumnType::Regcollation
            | ColumnType::Regconfig
            | ColumnType::Regdictionary
            | ColumnType::Regnamespace
            | ColumnType::Regtype => Ok(None),
            _ => Err(SQLError::Internal(format!(
                "unsupported regobject lookup type `{}`",
                ty.sql_name()
            ))),
        }
    }

    /// Resolve one OID-backed alias type to its `PostgreSQL` text output.
    fn resolve_regtype_output(
        &self,
        _ty: &ColumnType,
        _oid: i64,
    ) -> std::result::Result<Option<String>, String> {
        Ok(None)
    }

    /// The first schema of the session's search path that exists and that the role may use, or `None` when there is none, which `current_schema()` reports as NULL. A hook without a session reports `public`, the first schema of the default search path.
    fn current_schema(&self) -> std::result::Result<Option<String>, String> {
        Ok(Some(crate::catalog::PUBLIC_SCHEMA.into()))
    }

    fn current_user(&self) -> std::result::Result<Option<String>, crate::SQLError> {
        Ok(None)
    }

    fn session_user(&self) -> std::result::Result<Option<String>, crate::SQLError> {
        Ok(None)
    }

    /// Read a session setting. `None` means the parameter is unknown; errors must remain visible even for `current_setting(..., true)`.
    fn runtime_parameter(&self, _name: &str) -> Result<Option<String>> {
        Err(SQLError::Unsupported(
            "engine hook does not provide session settings".into(),
        ))
    }

    /// The live interval input/output convention. A catalog-only hook leaves the calling statement's captured style in force.
    fn temporal_interval_style(&self) -> Result<Option<uqa_core::TemporalIntervalStyle>> {
        Ok(None)
    }

    /// The validated zone of a live session. Detached timestamp input inherits the calling thread's temporal context, initially UTC.
    fn temporal_time_zone(&self) -> Result<Option<uqa_core::TemporalTimeZone>> {
        Ok(None)
    }

    /// Sleep in the session for `duration`, ending at once when the statement is canceled or times out (`pg_sleep`).
    fn sleep(&self, _duration: std::time::Duration) -> Result<()> {
        Err(SQLError::Unsupported(
            "engine hook does not provide session sleeps".into(),
        ))
    }

    /// Assign a session setting as `set_config(name, value, is_local)` does, restoring the reset setting for `None`, and return the new value as `SHOW` reports it.
    fn set_runtime_parameter(
        &self,
        _name: &str,
        _value: Option<&str>,
        _local: bool,
    ) -> Result<String> {
        Err(SQLError::Unsupported(
            "engine hook does not provide session settings".into(),
        ))
    }

    /// Resolve the existing schemas visible to the logical session.
    fn current_schemas(
        &self,
        _include_implicit: bool,
    ) -> std::result::Result<Option<Vec<String>>, String> {
        Ok(None)
    }

    /// Draw from an engine-owned logical-session PRNG. `None` keeps pure,
    /// engine-free expression evaluation available for library callers.
    fn random_value(&self) -> std::result::Result<Option<f64>, String> {
        Ok(None)
    }

    /// Draw every bit of one engine-owned logical-session PRNG word. Range
    /// functions use this instead of a floating-point sample so `bigint` and
    /// arbitrary-precision `numeric` bounds remain uniform.
    fn random_u64(&self) -> std::result::Result<Option<u64>, String> {
        Ok(None)
    }

    /// Reseed the logical-session PRNG. `false` means the hook does not own a
    /// mutable random stream and the caller must report the unsupported call.
    fn set_random_seed(&self, _seed: f64) -> std::result::Result<bool, String> {
        Ok(false)
    }

    /// Invoke a user-defined SQL / `PL/pgSQL` function. Consulted
    /// after built-in dispatch misses (and immediately for calls with
    /// named arguments, which built-ins never accept). `None` means
    /// no user-defined function with this name exists.
    fn call_user_function(
        &self,
        _name: &str,
        _args: &[(Option<String>, Value)],
    ) -> Option<Result<Value>> {
        None
    }

    fn call_bound_user_function(
        &self,
        _binding: &crate::ast::FunctionBinding,
        _args: &[(Option<String>, Value)],
    ) -> Option<Result<Value>> {
        None
    }

    /// Run a selected routine with its ordinary execution contract, then admit a distinct destination for the planning result before copying it. Arguments remain borrowed from their producing owner throughout the call.
    fn call_bound_user_function_with_control(
        &self,
        binding: &crate::ast::FunctionBinding,
        args: &[(Option<String>, Value)],
        control: &ProductionControl<'_>,
    ) -> Option<Result<Produced<Value>>> {
        if let Err(error) = control.check() {
            return Some(Err(error.into()));
        }
        self.call_bound_user_function(binding, args).map(|result| {
            let value = result?;
            control.check()?;
            if control.budget().is_none() {
                Ok(control.finish(value, None)?)
            } else {
                Ok(control.copy_value(&value)?)
            }
        })
    }

    /// Identity for successful bound routine metadata. A mutable context must
    /// decline reuse or change this identity when its types, registry or role change.
    /// Returning a valid identity also admits retaining this hook for a fixed
    /// lateral source; default/custom hooks are reconstructed at their original boundary.
    fn routine_description_scope(
        &self,
    ) -> Option<crate::routines::invocation::descriptions::RoutineDescriptionScope> {
        None
    }

    /// Optional metadata belongs to this prepared expression. Mutable/custom hooks preserve their ordinary invocation unless they explicitly support native scope validation.
    fn call_bound_user_function_with_descriptions(
        &self,
        binding: &crate::ast::FunctionBinding,
        args: &[(Option<String>, Value)],
        _descriptions: &crate::routines::invocation::descriptions::RoutineCallDescriptions,
        _control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Option<Result<Value>> {
        self.call_bound_user_function(binding, args)
    }
}

/// Read-only row interface used by the expression evaluator. Most callers
/// use a materialised [`ResultRow`], while hot execution paths can expose a
/// projected value slice without rebuilding a string-keyed map for every row.
/// The address space of a row lookup's column keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKeySpace {
    /// Physical slots of the resolution schema's rows.
    PhysicalSlot,
    /// Logical positions of the resolution schema's columns.
    LogicalPosition,
}

pub trait RowLookup {
    fn column(&self, name: &str) -> Option<&Value>;

    /// Whether an unqualified name identifies more than one visible input
    /// column. Callers must report SQLSTATE 42702 instead of selecting an
    /// arbitrary suffix match.
    fn column_is_ambiguous(&self, _name: &str) -> bool {
        false
    }

    fn qualified_column(&self, qualifier: &str, column: &str) -> Option<&Value>;

    /// Whether a qualified identity names more than one visible input column.
    fn qualified_column_is_ambiguous(&self, _qualifier: &str, _column: &str) -> bool {
        false
    }

    /// Return a value by the physical schema position used to construct this
    /// row view. Materialized named rows do not expose positional access;
    /// projected execution sources override it so compiled hot paths can avoid
    /// repeating string lookup for every expression and row.
    fn positional_column(&self, _index: usize) -> Option<&Value> {
        None
    }

    /// The schema whose name resolution `column` and `qualified_column` apply. A lookup returning it resolves names to keys with `column_key` and `qualified_column_key` and reads them with `keyed_value`, so `column(name)` equals `column_key(name).and_then(|key| keyed_value(key))`; the default disables key retention.
    fn resolution_schema(&self) -> Option<&crate::RowSchema> {
        None
    }

    /// The space the keys of `column_key` and `qualified_column_key` address. A key retained for one space is never read through a lookup of another.
    fn key_space(&self) -> RowKeySpace {
        RowKeySpace::PhysicalSlot
    }

    /// The key `column` reads `name` through under `resolution_schema`; `None` is a name the row does not carry.
    fn column_key(&self, _name: &str) -> Option<usize> {
        None
    }

    /// The key `qualified_column` reads `qualifier.column` through under `resolution_schema`.
    fn qualified_column_key(&self, _qualifier: &str, _column: &str) -> Option<usize> {
        None
    }

    /// The value at a key `column_key` or `qualified_column_key` produced; `None` for an absent or NULL value.
    fn keyed_value(&self, _key: usize) -> Option<&Value> {
        None
    }

    /// Resolve an executor-only relation attribute. Materialized SQL rows do
    /// not expose these structural slots.
    fn internal_column(&self, _column: InternalColumnRef) -> Option<&Value> {
        None
    }

    /// Read the structurally carried retrieval score for one relation. The qualifier selects a score-bearing source without exposing an executor field in the SQL column namespace.
    fn score_source(&self, _qualifier: Option<&str>) -> Option<&Value> {
        None
    }

    /// Whether the requested score source resolves to more than one retrieval relation.
    fn score_source_is_ambiguous(&self, _qualifier: Option<&str>) -> bool {
        false
    }

    /// Visit every logical column in schema order. Named rows use their map
    /// order; positional execution rows override this without materializing a
    /// map. The default keeps narrow projected lookup implementations source
    /// compatible when they deliberately do not expose whole-row semantics.
    fn visit_columns(&self, _visitor: &mut dyn FnMut(&str, &Value)) {}
}

impl RowLookup for ResultRow {
    fn column(&self, name: &str) -> Option<&Value> {
        self.get(name)
    }

    fn qualified_column(&self, _qualifier: &str, _column: &str) -> Option<&Value> {
        None
    }

    fn visit_columns(&self, visitor: &mut dyn FnMut(&str, &Value)) {
        for (column, value) in self {
            visitor(column, value);
        }
    }
}

pub struct EvalContext<'a> {
    pub row: Option<&'a ResultRow>,
    row_lookup: Option<&'a dyn RowLookup>,
    pub params: &'a [SQLParam],
    pub engine: Option<&'a dyn EngineHook>,
    enum_comparison_states: [Option<&'a super::enums::EnumComparisonState>; 4],
    builtins: Option<&'a dyn super::PreparedBuiltinCalls>,
}

impl<'a> EvalContext<'a> {
    pub fn new(row: Option<&'a ResultRow>, params: &'a [SQLParam]) -> Self {
        Self {
            row,
            row_lookup: row.map(|row| row as &dyn RowLookup),
            params,
            engine: None,
            enum_comparison_states: [None; 4],
            builtins: None,
        }
    }

    pub fn from_row_lookup(row: &'a dyn RowLookup, params: &'a [SQLParam]) -> Self {
        Self {
            // Whole-row materialization is needed only by correlated
            // subqueries. Ordinary scalar evaluation must remain on the
            // lookup/slot path.
            row: None,
            row_lookup: Some(row),
            params,
            engine: None,
            enum_comparison_states: [None; 4],
            builtins: None,
        }
    }

    pub fn with_engine(mut self, engine: &'a dyn EngineHook) -> Self {
        self.engine = Some(engine);
        self
    }

    pub fn with_prepared_builtins(mut self, sites: &'a dyn super::PreparedBuiltinCalls) -> Self {
        self.builtins = Some(sites);
        self
    }

    pub(super) fn builtin_metadata(
        &self,
        binding: &crate::ast::FunctionBinding,
    ) -> Option<&super::BuiltinCallMetadata> {
        self.builtins?.builtin_metadata(binding)
    }

    /// The state of the current bound enum call, supplied by its prepared execution owner.
    pub fn with_enum_comparison_state(
        mut self,
        state: Option<&'a super::enums::EnumComparisonState>,
    ) -> Self {
        self.enum_comparison_states[0] = state;
        self
    }

    /// Independent comparisons within one prepared expression, including the
    /// four operators of BETWEEN SYMMETRIC, retain separate type caches.
    pub fn with_enum_comparison_states(
        mut self,
        states: [Option<&'a super::enums::EnumComparisonState>; 4],
    ) -> Self {
        self.enum_comparison_states = states;
        self
    }

    pub(super) fn enum_comparison_state(&self) -> Option<&super::enums::EnumComparisonState> {
        self.enum_comparison_states[0]
    }

    pub(super) fn enum_comparison_state_at(
        &self,
        slot: usize,
    ) -> Option<&super::enums::EnumComparisonState> {
        self.enum_comparison_states[slot]
    }

    pub(super) fn with_type_schema<R>(&self, read: impl FnOnce(&crate::RowSchema) -> R) -> R {
        match self.row_lookup.and_then(RowLookup::resolution_schema) {
            Some(schema) => read(schema),
            None => read(&crate::RowSchema::default()),
        }
    }

    pub(super) fn row_lookup(&self) -> Result<&'a dyn RowLookup> {
        self.row_lookup
            .ok_or_else(|| SQLError::Internal("column reference without row context".into()))
    }

    /// Resolve an unqualified column through the same row semantics used by
    /// the AST evaluator. Physical scalar IR evaluators call this instead of
    /// reconstructing an [`Expr::Column`](crate::ast::Expr::Column) carrier.
    pub fn column_value(&self, name: &str) -> Result<Value> {
        self.column_value_with_control(name, &ProductionControl::uncontrolled())
            .map(|value| value.into_uncontrolled().expect("ordinary column value"))
    }

    /// Resolve the same row slot while its copied payload retains the caller's allowance and cancellation scopes.
    pub fn column_value_with_control(
        &self,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        control.check()?;
        let row = self.row_lookup()?;
        if row.column_is_ambiguous(name) {
            return Err(SQLError::AmbiguousColumn(name.to_string()));
        }
        Ok(control.copy_value(row.column(name).unwrap_or(&Value::Null))?)
    }

    /// Resolve a qualified column without constructing an AST expression.
    pub fn qualified_column_value(&self, qualifier: &str, column: &str) -> Result<Value> {
        self.qualified_column_value_with_control(
            qualifier,
            column,
            &ProductionControl::uncontrolled(),
        )
        .map(|value| {
            value
                .into_uncontrolled()
                .expect("ordinary qualified column value")
        })
    }

    /// Resolve a qualified slot with the same ambiguity and missing-value behavior under a retained output owner.
    pub fn qualified_column_value_with_control(
        &self,
        qualifier: &str,
        column: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        control.check()?;
        let row = self.row_lookup()?;
        if row.qualified_column_is_ambiguous(qualifier, column) {
            return Err(SQLError::AmbiguousColumn(format!("{qualifier}.{column}")));
        }
        Ok(control.copy_value(
            row.qualified_column(qualifier, column)
                .unwrap_or(&Value::Null),
        )?)
    }
}

#[cfg(test)]
mod production_tests;
