//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL routine definitions and static signature lookup contracts.

pub mod attributes;
pub mod body_parameters;
pub mod body_validation;
pub mod compilation;
mod composite_constants;
pub mod configuration;
pub mod declaration;
mod defaults;
pub mod definition_output;
pub mod dependencies;
pub mod diagnostics;
pub mod inlining;
pub mod lifecycle;
pub mod merge_columns;
pub mod native;
mod ownership;
pub mod privilege_inquiry;
pub mod regclass;
pub mod registration;
pub mod registry;
pub mod resolution;
pub mod result_check;
pub mod security;
pub use crate::plan::copy::{
    StoredRoutineDefinition, StoredRoutineParameterEdit, StoredRoutineStatementEdit,
    StoredStatementCompilation,
};
pub use ownership::{RetainedRoutineValue, SQLRoutine, SharedRoutineBody};

use crate::ast::{
    ColumnType, CreateFunction, FunctionBinding, FunctionReturns, RoutineInvocationBinding,
};
use crate::plan::UnifiedPlan;
use crate::type_resolution::{
    canonical_routine_type_name, BuiltinFunctionOverload, FunctionTypeResolver,
    RankedFunctionMatch, ResolvedFunctionOverload,
};
use crate::SQLError;
use std::sync::{Arc, OnceLock};

/// A registered routine: the persistable definition and its body as the catalog keeps it.
#[derive(Clone)]
pub struct SQLUserFunction {
    pub def: CreateFunction,
    pub body: RoutineBody,
    version: OnceLock<u64>,
}

impl SQLUserFunction {
    #[must_use]
    pub const fn new(def: CreateFunction, body: RoutineBody) -> Self {
        Self {
            def,
            body,
            version: OnceLock::new(),
        }
    }

    /// The identity of this catalog tuple, preserved through reload and rollback. A legacy definition starts from its immutable object identity; publication assigns a new revision even when it keeps every SQL attribute unchanged.
    #[must_use]
    pub fn catalog_revision(&self) -> Option<[u8; 16]> {
        self.def.catalog_revision.or(self.def.object_id)
    }

    /// A fingerprint for the compiled-body cache, including the published catalog revision so an identical replacement recompiles its body. Exact catalog dependency checks use `catalog_revision` instead of this hash.
    pub fn definition_version(&self) -> Result<u64, SQLError> {
        if let Some(version) = self.version.get() {
            return Ok(*version);
        }
        let encoded = serde_json::to_vec(&self.def).map_err(|error| {
            SQLError::Internal(format!(
                "encode routine `{}` definition: {error}",
                self.def.name
            ))
        })?;
        // FNV-1a over the encoded definition.
        let version = encoded
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
            });
        Ok(*self.version.get_or_init(|| version))
    }
}

/// A routine body as the catalog keeps it. A SQL-standard body is bound when the routine is defined, as `PostgreSQL` stores `prosqlbody` as parse trees that name objects by OID. A body given as a string is compiled by each session that uses the routine, as the backend function cache compiles `prosrc`, so its names resolve when that session first needs them.
/// A routine body as the catalog keeps it.
#[derive(Clone)]
pub enum RoutineBody {
    /// A SQL-standard body, which the statement that defines the routine analyzes and binds.
    Bound(SharedRoutineBody),
    /// A body given as a string, which the catalog keeps as text, as `PostgreSQL` keeps `prosrc`: `CREATE FUNCTION` validates it only under `check_function_bodies`, and each session compiles it when it first calls the routine, so a body that no longer compiles reports its error then.
    Source,
    /// The signature carries an admitted host operation with no SQL source.
    External,
}

impl RoutineBody {
    /// Before stored SQL syntax has been rebound, the definition owns
    /// the choice between session compilation and direct host execution.
    pub fn uncompiled(definition: &CreateFunction) -> Self {
        match &definition.body {
            crate::ast::FunctionBody::External(_) => Self::External,
            crate::ast::FunctionBody::Source(_) | crate::ast::FunctionBody::Statements(_) => {
                Self::Source
            }
        }
    }
}

/// The body a static analysis sees, or `None` when the body does not compile in this session. Such a routine cannot run in the session, and running it reports the compilation error, as `PostgreSQL` compiles a routine only when it runs; internal failures still propagate.
pub fn analyzable_routine_body(
    resolution: &(impl RoutineResolution + ?Sized),
    function: &SQLUserFunction,
) -> Result<Option<crate::routines::SharedRoutineBody>, SQLError> {
    if matches!(function.body, RoutineBody::External) {
        return Ok(None);
    }
    match resolution.routine_analysis_body(function) {
        Ok(body) => Ok(Some(body)),
        Err(error) if matches!(error.primary(), SQLError::Internal(_)) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Executable form of a routine body.
#[derive(Clone)]
pub enum CompiledFunctionBody {
    PLpgSQL(crate::plpgsql::PLpgSQLFunction),
    SQL(Vec<UnifiedPlan>),
}
pub fn is_routine_namespace_lookup_error(error: &SQLError) -> bool {
    matches!(
        error,
        SQLError::Routine { sqlstate, message }
            if sqlstate == "3F000"
                || (sqlstate == "42501"
                    && message.starts_with("permission denied for schema "))
    )
}

/// Function-catalog operations required by static query binding. The interface deliberately excludes storage, transaction, locking, and execution services so the binder can run against a deterministic catalog fixture.
#[derive(Clone, Copy, Default)]
pub struct VisibleFunctionSetness {
    pub found: bool,
    /// `None` means either no scalar declaration or differing set-returning declarations.
    pub uniform: Option<bool>,
}

pub trait RoutineResolution: FunctionTypeResolver {
    fn model_signature(
        &self,
        _request: crate::catalog::extensions::ScanRequest<'_>,
        _control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<crate::catalog::extensions::ModelSignature, SQLError> {
        Err(SQLError::Routine {
            sqlstate: "42704".into(),
            message: "data model catalog is unavailable".into(),
        })
    }

    /// A call can name a visible type. A missing type leaves ordinary overload
    /// resolution in charge. Catalog-free contexts see only built-in types.
    fn lookup_type_call_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
        crate::catalog::builtin_routines::with_catalog_name(name, control, |local| {
            Ok(
                crate::catalog::type_metadata::builtin_scalar_type_by_name(local)
                    .map(|ty| ty.clone_with_control(control))
                    .transpose()?,
            )
        })
    }

    fn has_registered_scalar_function(&self, _name: &str) -> bool {
        false
    }

    /// Native registries admit normalized lookup keys before allocation; external catalogs retain their existing scalar callback.
    fn has_registered_scalar_function_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        control.check()?;
        let registered = self.has_registered_scalar_function(name);
        control.check()?;
        Ok(registered)
    }

    /// The compiled body of a routine as this session executes it: a bound body as defined, or a source body as this session compiled it. A resolver without a session holds only bound bodies.
    fn routine_body(
        &self,
        function: &SQLUserFunction,
    ) -> Result<crate::routines::SharedRoutineBody, SQLError> {
        match &function.body {
            RoutineBody::Bound(body) => Ok(Arc::clone(body)),
            RoutineBody::Source | RoutineBody::External => Err(SQLError::Internal(format!(
                "routine `{}` has no session to compile its body",
                function.def.name
            ))),
        }
    }

    /// Inspect a body for static effects and portal dependencies. A session may
    /// compile source independently here without creating its execution cache
    /// entry or issuing diagnostics for a body the query never reaches.
    fn routine_analysis_body(
        &self,
        function: &SQLUserFunction,
    ) -> Result<crate::routines::SharedRoutineBody, SQLError> {
        self.routine_body(function)
    }

    fn has_registered_table_function(&self, _name: &str) -> bool {
        false
    }

    /// Native registries admit normalized lookup keys before allocation; external catalogs retain their established boolean callback.
    fn has_registered_table_function_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        control.check()?;
        let registered = self.has_registered_table_function(name);
        control.check()?;
        Ok(registered)
    }

    /// A registered function's stable output names, available without calling
    /// it. `None` means its result supplies the descriptor at execution.
    fn registered_table_function_columns(&self, _name: &str) -> Option<Vec<String>> {
        None
    }

    /// Native registries copy borrowed declarations under the request allowance; external catalogs retain their metadata callback.
    fn registered_table_function_columns_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<Vec<String>>>, SQLError> {
        control.check()?;
        self.registered_table_function_columns(name)
            .map(|columns| {
                let mut output = uqa_core::memory::ProductionVec::new(*control);
                for column in columns {
                    output.push_produced(control.copy_text(&column)?)?;
                }
                Ok(output.finish()?)
            })
            .transpose()
    }

    fn has_registered_aggregate_function(&self, _name: &str) -> bool {
        false
    }

    fn has_registered_aggregate_function_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        control.check()?;
        let registered = self.has_registered_aggregate_function(name);
        control.check()?;
        Ok(registered)
    }

    fn lookup_visible_sql_functions(
        &self,
        _name: &str,
    ) -> Result<Option<Vec<crate::routines::SQLRoutine>>, SQLError> {
        Ok(None)
    }

    /// Native catalogs inspect immutable buckets; external catalogs preserve their visible lookup.
    fn has_visible_sql_functions_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        control.check()?;
        let found = self.lookup_visible_sql_functions(name)?.is_some();
        control.check()?;
        Ok(found)
    }

    /// A registered operator uses field syntax unless a visible routine can
    /// accept this many arguments and therefore needs ordinary type resolution.
    fn has_visible_function_arity_with_control(
        &self,
        name: &str,
        count: usize,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        control.check()?;
        let functions = self.lookup_visible_sql_functions_for_analysis(name)?;
        for function in functions.iter().flatten() {
            control.check()?;
            if function.def.accepts_function_arity(count) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Resolve candidate metadata without refreshing session-visible function state during analysis.
    fn lookup_visible_sql_functions_for_analysis(
        &self,
        name: &str,
    ) -> Result<Option<Vec<crate::routines::SQLRoutine>>, SQLError> {
        self.lookup_visible_sql_functions(name)
    }

    /// Observe the same visible, signature-shadowed candidates used by ordinary analysis without requiring a copied native candidate list.
    fn visible_function_setness_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<VisibleFunctionSetness, SQLError> {
        control.check()?;
        let candidates = self.lookup_visible_sql_functions_for_analysis(name)?;
        let mut result = VisibleFunctionSetness {
            found: candidates.is_some(),
            uniform: None,
        };
        let mut first = None;
        let mut mixed = false;
        for function in candidates
            .iter()
            .flatten()
            .filter(|function| !function.def.is_procedure)
        {
            control.check()?;
            let set = function.def.returns_set();
            match first {
                None => first = Some(set),
                Some(first) => mixed |= first != set,
            }
        }
        result.uniform = first.filter(|_| !mixed);
        Ok(result)
    }

    /// Observe visible set-returning declarations without constructing candidate snapshots in native catalogs. External adapters retain their existing analysis lookup.
    fn visible_function_returns_set_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        control.check()?;
        let candidates = self.lookup_visible_sql_functions_for_analysis(name)?;
        let mut returns_set = false;
        for function in candidates.iter().flatten() {
            control.check()?;
            if !function.def.is_procedure && function.def.returns_set() {
                returns_set = true;
                break;
            }
        }
        Ok(returns_set)
    }

    /// Resolve an exact stored routine name without repeating visible-name lookup.
    fn lookup_bound_sql_functions(&self, _name: &str) -> Option<Vec<crate::routines::SQLRoutine>> {
        None
    }

    fn lookup_bound_sql_functions_by_binding(
        &self,
        _binding: &FunctionBinding,
    ) -> Option<Vec<crate::routines::SQLRoutine>> {
        None
    }

    /// Select an already bound scalar routine. Native registries borrow their immutable bucket; custom catalogs may supply their existing candidate snapshot.
    fn select_bound_function_with_control(
        &self,
        binding: &FunctionBinding,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<crate::routines::SQLRoutine>, SQLError> {
        control.check()?;
        let candidates = self.lookup_bound_sql_functions_by_binding(binding);
        lifecycle::lookup::select_bound_function_with_control(
            candidates.iter().flatten(),
            binding,
            control,
        )
    }

    fn resolve_static_sql_function(
        &self,
        _name: &str,
        _binding: Option<&FunctionBinding>,
        _argument_names: &[Option<String>],
        _argument_types: &[Option<ColumnType>],
        _explicit_variadic: bool,
    ) -> Result<Option<crate::routines::SQLRoutine>, SQLError> {
        Ok(None)
    }

    /// Observe strictness after the same static function selection; native overload workspace retains the invoking allowance.
    fn resolve_static_sql_function_strictness_with_control(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        call: crate::type_resolution::RoutineCallDescriptor<'_>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<bool>, SQLError> {
        control.check()?;
        let selected = self.resolve_static_sql_function(
            name,
            binding,
            call.argument_names,
            call.argument_types,
            call.explicit_variadic,
        )?;
        control.check()?;
        Ok(selected.map(|function| function.def.strict))
    }

    /// Select the same routine as static expression analysis and observe only its set-returning declaration. Native adapters retain admitted overload workspace; external adapters keep the existing selection callback.
    fn resolve_static_sql_function_setness_with_control(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<ColumnType>],
        explicit_variadic: bool,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<bool>, SQLError> {
        control.check()?;
        let result = self.resolve_static_sql_function(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
        )?;
        control.check()?;
        Ok(result.map(|function| function.def.returns_set()))
    }

    fn resolve_static_sql_function_match(
        &self,
        _name: &str,
        _binding: Option<&FunctionBinding>,
        _argument_names: &[Option<String>],
        _argument_types: &[Option<ColumnType>],
        _explicit_variadic: bool,
    ) -> Result<Option<StaticFunctionMatch>, SQLError> {
        Ok(None)
    }

    /// Keep the selected invocation owned while callers derive table-result metadata.
    fn resolve_static_sql_function_match_with_control(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        call: crate::type_resolution::RoutineCallDescriptor<'_>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<resolution::OwnedStaticFunctionMatch>, SQLError> {
        control.check()?;
        self.resolve_static_sql_function_match(
            name,
            binding,
            call.argument_names,
            call.argument_types,
            call.explicit_variadic,
        )?
        .map(|matched| {
            Ok(resolution::OwnedStaticFunctionMatch {
                function: matched.function,
                invocation: crate::plan::copy::copy_syntax_with_control(
                    matched.invocation.as_ref(),
                    control,
                )?,
            })
        })
        .transpose()
    }

    /// Construct the selected table-call binding without adding scalar output-type validation.
    fn resolve_static_sql_function_binding_with_control(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<ColumnType>],
        explicit_variadic: bool,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<FunctionBinding>>, SQLError> {
        control.check()?;
        self.resolve_static_sql_function_match(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
        )?
        .map(|matched| matched.binding_with_control(control))
        .transpose()
    }

    fn resolve_table_function_overload_with_builtins_and_control(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        call: crate::type_resolution::RoutineCallDescriptor<'_>,
        builtins: &[BuiltinFunctionOverload],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<ResolvedFunctionOverload>>, SQLError> {
        control.check()?;
        self.resolve_table_function_overload_with_builtins(
            name,
            binding,
            call.argument_names,
            call.argument_types,
            call.explicit_variadic,
            builtins,
        )?
        .map(|selected| selected.clone_with_control(control))
        .transpose()
    }

    fn resolve_table_function_overload_with_builtins(
        &self,
        _name: &str,
        _binding: Option<&FunctionBinding>,
        _argument_names: &[Option<String>],
        _argument_types: &[Option<ColumnType>],
        _explicit_variadic: bool,
        _builtins: &[BuiltinFunctionOverload],
    ) -> Result<Option<ResolvedFunctionOverload>, SQLError> {
        Ok(None)
    }
}

/// Select the exact retained routine identity and declared signature without rebinding its name or executing its body.
pub fn selected_bound_function(
    routines: &dyn RoutineResolution,
    binding: &FunctionBinding,
) -> Option<crate::routines::SQLRoutine> {
    selected_bound_function_with_control(
        routines,
        binding,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary selected routine lookup cannot be cancelled or limited")
}

pub fn selected_bound_function_with_control(
    routines: &dyn RoutineResolution,
    binding: &FunctionBinding,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<crate::routines::SQLRoutine>, SQLError> {
    control.check()?;
    if binding.builtin || binding.resolution_error.is_some() || binding.object_id.is_none() {
        return Ok(None);
    }
    routines.select_bound_function_with_control(binding, control)
}

pub(crate) fn routine_signature_matches_with_control(
    definition: &CreateFunction,
    types: &[String],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<bool, SQLError> {
    crate::catalog::work::inline(names_production::signature_matches(
        definition,
        types,
        control,
        &mut (),
    ))
}

pub fn routine_signature_types(def: &CreateFunction) -> Vec<String> {
    def.identity_params()
        .map(|parameter| canonical_routine_type_name(&parameter.type_name))
        .collect()
}

/// Catalog order for overloads published by creation, rename and restore.
pub fn compare_routine_overloads(
    left: &CreateFunction,
    right: &CreateFunction,
) -> std::cmp::Ordering {
    routine_signature_types(left)
        .cmp(&routine_signature_types(right))
        .then_with(|| left.is_procedure.cmp(&right.is_procedure))
}

pub fn routine_returns_anonymous_record(def: &CreateFunction) -> bool {
    routine_returns_anonymous_record_with_control(
        def,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary routine return category")
}

pub(super) struct AggregateLookup<'a, R: ?Sized>(pub(super) &'a R);
impl<R: RoutineResolution + ?Sized> crate::plan::AggregateClassifier for AggregateLookup<'_, R> {
    fn is_registered_aggregate(&self, name: &str) -> bool {
        self.0.has_registered_aggregate_function(name)
    }
    fn is_registered_aggregate_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        self.0
            .has_registered_aggregate_function_with_control(name, control)
    }
}

pub struct StaticFunctionMatch {
    pub function: crate::routines::SQLRoutine,
    pub invocation: Box<RoutineInvocationBinding>,
    pub argument_types: Vec<String>,
    pub raw_exact_matches: usize,
    pub exact_matches: usize,
    pub preferred_matches: usize,
    pub variadic_expansion: bool,
    pub default_error: Option<crate::type_resolution::RoutineSignatureMatchError>,
}

impl StaticFunctionMatch {
    pub fn binding_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<FunctionBinding>, SQLError> {
        resolution::selected_binding(
            &self.function,
            crate::plan::copy::copy_syntax_with_control(self.invocation.as_ref(), control)?,
            None,
            control,
        )
    }

    pub fn binding(&self) -> FunctionBinding {
        FunctionBinding {
            object_id: self.function.def.object_id,
            builtin_oid: None,
            name: self.function.def.name.as_str().into(),
            argument_types: routine_signature_types(&self.function.def),
            builtin: false,
            dispatch: None,
            invocation: Some(self.invocation.clone()),
            value_binding: None,
            resolution_error: None,
            input_collation: None,
        }
    }
}

impl RankedFunctionMatch for StaticFunctionMatch {
    fn argument_types(&self) -> &[String] {
        &self.argument_types
    }

    fn raw_exact_matches(&self) -> usize {
        self.raw_exact_matches
    }

    fn exact_matches(&self) -> usize {
        self.exact_matches
    }

    fn preferred_matches(&self) -> usize {
        self.preferred_matches
    }

    fn is_variadic_expansion(&self) -> bool {
        self.variadic_expansion
    }
}

fn support_signature(entry: &crate::catalog::builtin_routines::BuiltinRoutineCatalogEntry) -> bool {
    use crate::catalog::type_metadata::INTERNAL_OID;
    entry.argument_types == [INTERNAL_OID] && entry.return_type == INTERNAL_OID
}

pub fn builtin_routine_support_oid(name: &str) -> Option<i64> {
    use crate::catalog::builtin_routines::{bootstrap_routines_named, lookup_catalog_name};
    lookup_catalog_name(name, |local| {
        bootstrap_routines_named(local)
            .iter()
            .find(|entry| support_signature(entry))
            .map(|entry| entry.oid)
    })
}

pub fn function_binding_matches(binding: &FunctionBinding, target: &FunctionBinding) -> bool {
    if binding.builtin || target.builtin {
        return false;
    }
    match (binding.object_id, target.object_id) {
        (Some(binding), Some(target)) => binding == target,
        (None, None) => {
            binding.name == target.name && binding.argument_types == target.argument_types
        }
        _ => false,
    }
}

pub fn routine_local_name(name: &str) -> Result<String, SQLError> {
    routine_local_name_with_control(name, &uqa_core::memory::ProductionControl::uncontrolled()).map(
        |name| {
            name.into_uncontrolled()
                .expect("ordinary routine local name")
        },
    )
}

mod names_production;
pub(crate) use names_production::signature_matches;
pub use names_production::{
    routine_local_name_with_control, routine_returns_anonymous_record_with_control,
    routine_signature_types_from_input,
};

pub fn routine_kind(def: &CreateFunction) -> &'static str {
    if def.is_procedure {
        "procedure"
    } else {
        "function"
    }
}

pub mod anonymous_block;
pub mod call;
pub mod invocation;
