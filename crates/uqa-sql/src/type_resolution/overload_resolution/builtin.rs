//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Local overload resolution borrows immutable declarations and owns matching workspace plus the selected binding.

mod variadic;

use super::{
    bound_function_resolution_error, builtin_canonical_type_name, candidates::Candidates,
    canonical_column_type_name_with_control, canonical_routine_type_name_with_control,
    function_resolution_error, rank_function_matches_with_control, MatchedBuiltinFunction,
    MatchedFunctionSignature, RankedFunctionMatch, SignatureParameters,
};
use crate::{
    ast::FunctionBinding,
    type_resolution::{BuiltinFunctionOverload, ResolvedFunctionOverload, RoutineCallDescriptor},
    ColumnType, SQLError,
};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    ValueRetentionError,
};

impl BuiltinFunctionOverload {
    /// Read the argument and result types from a single bootstrap procedure declaration.
    pub(crate) fn from_catalog_entry(
        entry: &crate::catalog::builtin_routines::BuiltinRoutineCatalogEntry,
        supplied: usize,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, SQLError> {
        let variadic_type = entry.variadic_type();
        if variadic_type == crate::ast::ExpressionPseudoType::Any as i64
            && supplied < entry.argument_types.len()
        {
            return Ok(None);
        }
        let declared_type = |oid: i64| {
            let oid = u32::try_from(oid)
                .map_err(|_| SQLError::Internal("invalid bootstrap type OID".into()))?;
            crate::catalog::type_metadata::builtin_routine_type_with_control(oid, control)?
                .ok_or_else(|| {
                    SQLError::Internal(format!("unknown bootstrap routine type OID {oid}"))
                })
        };
        let mut arguments = ProductionVec::new(*control);
        arguments.reserve(entry.argument_types.len())?;
        for &oid in entry.argument_types {
            arguments.push_produced(declared_type(oid)?)?;
        }
        Ok(Some(Self::from_catalog_types(
            entry.name,
            Some(entry.identity().nonzero_oid()),
            crate::catalog::builtin_routines::TextOutputFunction::by_oid(entry.oid)
                .map(crate::ast::FunctionDispatch::TextOutput)
                .or_else(|| {
                    crate::catalog::json_path::JSONExtractPathFunction::by_oid(entry.oid)
                        .map(crate::catalog::json_path::JSONExtractPathFunction::dispatch)
                })
                .or_else(|| crate::catalog::builtin_routines::fixed_procedure_dispatch(entry.oid)),
            entry.argument_names,
            arguments.finish()?,
            declared_type(entry.return_type)?,
            entry.default_arguments,
            variadic_type != 0,
            control,
        )?))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "copy the catalog signature and its selected implementation into one candidate"
    )]
    pub(crate) fn from_catalog_types(
        local: &str,
        oid: Option<std::num::NonZeroU32>,
        dispatch: Option<crate::ast::FunctionDispatch>,
        labels: &[&str],
        arguments: Produced<Vec<ColumnType>>,
        result: Produced<ColumnType>,
        default_arguments: usize,
        variadic: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, ValueRetentionError> {
        let schema = if crate::catalog::builtin_routines::AGEFunction::bound(oid).is_some() {
            crate::catalog::AG_CATALOG_SCHEMA
        } else {
            crate::catalog::PG_CATALOG_SCHEMA
        };
        let name = control.format(format_args!("{schema}.{local}"))?;
        let mut names = ProductionVec::new(*control);
        names.reserve(arguments.len())?;
        for index in 0..arguments.len() {
            let label = labels
                .get(index)
                .map(|name| control.copy_text(name))
                .transpose()?;
            let (value, memory) = label.map_or((None, control.empty_reservation()), |label| {
                let (name, memory) = label.into_parts();
                (Some(name), memory)
            });
            names.push_produced(control.finish(value, memory)?)?;
        }
        let (name, identity_memory) = name.into_parts();
        let (argument_names, label_memory) = names.finish()?.into_parts();
        let (argument_types, types_memory) = arguments.into_parts();
        let (return_type, result_memory) = result.into_parts();
        control.finish(
            Self {
                oid,
                dispatch,
                variadic,
                name,
                argument_names,
                argument_types,
                default_arguments,
                return_type,
            },
            control.combine(
                control.combine(identity_memory, label_memory),
                control.combine(types_memory, result_memory),
            ),
        )
    }
}

impl SignatureParameters for BuiltinFunctionOverload {
    fn declared_type(&self, index: usize) -> Option<&ColumnType> {
        self.argument_types.get(index)
    }
    fn accepts_polymorphic_types(&self) -> bool {
        true
    }
    fn parameter_count(&self) -> usize {
        self.argument_types.len()
    }
    fn name(&self, index: usize) -> Option<&str> {
        self.argument_names[index].as_deref()
    }
    fn has_default(&self, index: usize) -> bool {
        index >= self.argument_types.len() - self.default_arguments
    }
    fn canonical_type(
        &self,
        index: usize,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, ValueRetentionError> {
        canonical_column_type_name_with_control(&self.argument_types[index], control)
    }
    fn builtin_canonical_type(&self, index: usize) -> Option<&'static str> {
        builtin_canonical_type_name(&self.argument_types[index])
    }
}

#[must_use]
pub fn builtin_name_matches(name: &str, builtin_name: &str) -> bool {
    if name.contains('.') {
        name.eq_ignore_ascii_case(builtin_name)
    } else {
        builtin_name
            .rsplit('.')
            .next()
            .is_some_and(|local| local.eq_ignore_ascii_case(name))
    }
}

#[must_use]
pub fn builtin_binding_matches(
    builtin: &BuiltinFunctionOverload,
    binding: &FunctionBinding,
) -> bool {
    builtin_binding_matches_with_control(builtin, binding, &ProductionControl::uncontrolled())
        .expect("ordinary binding matching cannot be cancelled or limited")
}

pub(crate) fn builtin_binding_matches_with_control(
    builtin: &BuiltinFunctionOverload,
    binding: &FunctionBinding,
    control: &ProductionControl<'_>,
) -> Result<bool, ValueRetentionError> {
    control.check()?;
    if let (Some(candidate), Some(selected)) = (builtin.oid, binding.builtin_oid) {
        return Ok(candidate == selected);
    }
    if !builtin.name.eq_ignore_ascii_case(&binding.name)
        || builtin.argument_types.len() != binding.argument_types.len()
    {
        return Ok(false);
    }
    for (ty, selected) in builtin.argument_types.iter().zip(&binding.argument_types) {
        let canonical = canonical_column_type_name_with_control(ty, control)?;
        let selected = canonical_routine_type_name_with_control(selected, control)?;
        if *canonical != *selected {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn match_builtin(
    builtin: &BuiltinFunctionOverload,
    call: RoutineCallDescriptor<'_>,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<MatchedFunctionSignature>>, ValueRetentionError> {
    if builtin.default_arguments > builtin.argument_types.len()
        || builtin.argument_names.len() != builtin.argument_types.len()
    {
        return Ok(None);
    }
    variadic::match_call(builtin, call, catalog, control)
}

#[must_use]
pub fn match_builtin_function_overload(
    builtin: BuiltinFunctionOverload,
    argument_names: &[Option<String>],
    argument_types: &[Option<ColumnType>],
) -> Option<MatchedBuiltinFunction> {
    match_builtin_function_call(
        builtin,
        RoutineCallDescriptor {
            argument_names,
            argument_types,
            explicit_variadic: false,
        },
    )
}

#[must_use]
pub fn match_builtin_function_call(
    builtin: BuiltinFunctionOverload,
    call: RoutineCallDescriptor<'_>,
) -> Option<MatchedBuiltinFunction> {
    let matched = match_builtin(&builtin, call, None, &ProductionControl::uncontrolled())
        .expect("ordinary signature matching cannot be cancelled or limited")?
        .into_uncontrolled()
        .expect("ordinary matching workspace has no reservation");
    Some(MatchedBuiltinFunction {
        overload: builtin,
        argument_types: matched.argument_types,
        argument_positions: matched.argument_positions,
        raw_exact_matches: matched.raw_exact_matches,
        exact_matches: matched.exact_matches,
        preferred_matches: matched.preferred_matches,
    })
}

pub fn resolve_local_builtin_overload(
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_names: &[Option<String>],
    argument_types: &[Option<ColumnType>],
    builtins: &[BuiltinFunctionOverload],
) -> Result<ResolvedFunctionOverload, SQLError> {
    super::resolve_local_builtin_overload_with_control(
        name,
        binding,
        argument_names,
        argument_types,
        builtins,
        &ProductionControl::uncontrolled(),
    )
    .map(|result| {
        result
            .into_uncontrolled()
            .expect("ordinary selected binding has no reservation")
    })
}

pub(in crate::type_resolution) fn resolve_local_builtin_overload_with_control(
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_names: &[Option<String>],
    argument_types: &[Option<ColumnType>],
    builtins: &[BuiltinFunctionOverload],
    control: &ProductionControl<'_>,
) -> Result<Produced<ResolvedFunctionOverload>, SQLError> {
    resolve_local_builtin_call_with_control(
        name,
        binding,
        RoutineCallDescriptor {
            argument_names,
            argument_types,
            explicit_variadic: false,
        },
        builtins,
        control,
    )
}

fn resolve_bootstrap_scalar(
    name: &str,
    binding: Option<&FunctionBinding>,
    call: RoutineCallDescriptor<'_>,
    resolver: Option<&dyn crate::FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ResolvedFunctionOverload>>, SQLError> {
    let entries = crate::catalog::builtin_routines::bootstrap_candidates(name, binding, control)?;
    if !entries.iter().any(|entry| {
        crate::catalog::builtin_routines::JSONFunction::by_oid(entry.oid)
            .is_some_and(|function| !function.returns_set() || function.returns_record())
            || crate::catalog::builtin_routines::UnicodeFunction::by_oid(entry.oid).is_some()
            || crate::catalog::builtin_routines::ValueOutput::declared(entry.oid).is_some()
            || entry.has_variadic_any()
            || entry.output_type().is_some()
            || crate::catalog::operators::procedure_oid(entry.oid).is_some()
            || crate::ast::RangeFunctionOperation::for_procedure(entry.oid).is_some()
    }) || binding.is_none()
        && resolver
            .map(|resolver| resolver.has_untyped_function_with_control(name, control))
            .transpose()?
            .unwrap_or(false)
    {
        return Ok(None);
    }
    let mut candidates = ProductionVec::new(*control);
    for entry in entries {
        if let Some(candidate) =
            BuiltinFunctionOverload::from_catalog_entry(entry, call.argument_types.len(), control)?
        {
            candidates.push_produced(candidate)?;
        }
    }
    let candidates = candidates.finish()?;
    // Older name-only observations still need overload selection to acquire an invocation contract.
    let binding = binding.filter(|entry| {
        !entry.builtin
            || entry.builtin_oid.is_some()
            || entry.dispatch.is_some()
            || !entry.argument_types.is_empty()
    });
    let selected = call.resolve_with_declarations(name, binding, &candidates, resolver, control)?;
    let Some(entry) = selected.binding.scalar_source_entry() else {
        return Ok(Some(selected));
    };
    let Some(operation) = crate::ast::RangeFunctionOperation::for_procedure(entry.oid) else {
        return Ok(Some(selected));
    };
    let (mut selected, memory) = selected.into_parts();
    let additional = super::super::range::bind_predicate(
        name,
        &mut selected.binding,
        entry,
        operation,
        call,
        resolver,
        control,
    )?;
    Ok(Some(
        control.finish(selected, control.combine(memory, additional))?,
    ))
}

impl RoutineCallDescriptor<'_> {
    /// Complete a procedure selected by a catalog operator or cast. The
    /// stored identity determines the procedure even if another overload
    /// would now win an unqualified call in the current search path.
    pub(in crate::type_resolution) fn bind_procedure(
        self,
        identity: &FunctionBinding,
        resolver: &dyn crate::FunctionTypeResolver,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<FunctionBinding>, SQLError> {
        let selected = if let Some(selected) =
            self.resolve_catalog_scalar(&identity.name, Some(identity), Some(resolver), control)?
        {
            selected
        } else {
            resolver
                .resolve_function_overload_with_control(
                    &identity.name,
                    Some(identity),
                    self.argument_names,
                    self.argument_types,
                    self.explicit_variadic,
                    control,
                )?
                .ok_or_else(|| {
                    SQLError::Internal(format!("missing catalog procedure {}", identity.name))
                })?
        };
        Ok(selected.binding.clone_with_control(control)?)
    }

    /// Rank bootstrap procedure declarations and JSON path scalars with visible user overloads.
    pub(crate) fn resolve_catalog_scalar(
        self,
        name: &str,
        binding: Option<&FunctionBinding>,
        resolver: Option<&dyn crate::FunctionTypeResolver>,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<ResolvedFunctionOverload>>, SQLError> {
        let mut declarations = ProductionVec::new(*control);
        for overload in crate::catalog::builtin_routines::AGEFunction::overloads(
            name,
            binding,
            self.argument_types.len(),
        ) {
            if let Some(declaration) = BuiltinFunctionOverload::from_catalog_entry(
                &overload.entry(),
                self.argument_types.len(),
                control,
            )? {
                declarations.push_produced(declaration)?;
            }
        }
        if !declarations.is_empty() {
            return self
                .resolve_with_declarations(name, binding, &declarations, resolver, control)
                .map(Some);
        }
        if let Some(selected) = resolve_bootstrap_scalar(name, binding, self, resolver, control)? {
            return Ok(Some(selected));
        }
        super::super::json_path::resolve_call(name, binding, self, resolver, control)
    }

    /// Rank these native declarations with the session's visible routines, or with each other when no catalog supplies a candidate.
    pub(crate) fn resolve_with_declarations(
        self,
        name: &str,
        binding: Option<&FunctionBinding>,
        declarations: &[BuiltinFunctionOverload],
        resolver: Option<&dyn crate::FunctionTypeResolver>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<ResolvedFunctionOverload>, SQLError> {
        if let Some(resolver) = resolver {
            if let Some(selected) = resolver.resolve_function_overload_with_builtins_and_control(
                name,
                binding,
                self.argument_names,
                self.argument_types,
                self.explicit_variadic,
                declarations,
                control,
            )? {
                return Ok(selected);
            }
        }
        resolve_local_builtin_call_with_control(name, binding, self, declarations, control)
    }
}

pub(crate) fn resolve_local_builtin_call_with_control(
    name: &str,
    binding: Option<&FunctionBinding>,
    call: RoutineCallDescriptor<'_>,
    builtins: &[BuiltinFunctionOverload],
    control: &ProductionControl<'_>,
) -> Result<Produced<ResolvedFunctionOverload>, SQLError> {
    let selected = select_call_with_control(name, binding, call, builtins, None, control)?;
    let overload = resolved(selected, binding, call.argument_types, control)?;
    select_element_descriptor(overload, call.argument_types, control)
}

/// Both scalar and table invocations reach this point after overload ranking.
/// Bind the actual element descriptor while input identities are available,
/// including the type of a NULL base and the written order of named arguments.
fn select_element_descriptor(
    selected: Produced<ResolvedFunctionOverload>,
    arguments: &[Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<Produced<ResolvedFunctionOverload>, SQLError> {
    use crate::ast::FunctionValueBinding;
    use crate::catalog::builtin_routines::{JSONFunction, UnnestFunction};
    let binding = &selected.binding;
    let (element, returns_base) = if let Some(function) =
        JSONFunction::for_call(&binding.name, Some(binding))
    {
        let Some(index) = function.base_argument(binding) else {
            return Ok(selected);
        };
        let base = arguments
            .get(index)
            .and_then(Option::as_ref)
            .ok_or_else(crate::type_resolution::polymorphic_unknown)?;
        if base.composite_reference().is_none() && !matches!(base, ColumnType::Record) {
            if matches!(
                base,
                ColumnType::Pseudo(crate::ast::ExpressionPseudoType::Unknown)
            ) {
                return Err(crate::type_resolution::polymorphic_unknown());
            }
            return Err(function.invalid_base());
        }
        (base, function.returns_record())
    } else if UnnestFunction::for_call(&binding.name, Some(binding)) == Some(UnnestFunction::Array)
    {
        let Some(element) = arguments
            .first()
            .and_then(Option::as_ref)
            .and_then(crate::type_resolution::array_element_type)
        else {
            return Ok(selected);
        };
        (element, false)
    } else {
        return Ok(selected);
    };
    let (mut selected, mut memory) = selected.into_parts();
    if returns_base {
        let (ty, extra) = element.clone_with_control(control)?.into_parts();
        selected.return_type = ty;
        memory = control.combine(memory, extra);
    }
    if let Some(reference) = element.composite_reference() {
        let oid = std::num::NonZeroU32::new(reference.oid)
            .ok_or_else(|| SQLError::Internal("invalid result composite type OID".into()))?;
        let header = control.reserve(size_of::<FunctionValueBinding>())?;
        selected.binding.value_binding =
            Some(Box::new(FunctionValueBinding::CompositeElement(oid)));
        memory = control.combine(memory, header);
    }
    Ok(control.finish(selected, memory)?)
}

pub(in crate::type_resolution) fn select_local_builtin_with_control<'a>(
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_names: &[Option<String>],
    argument_types: &[Option<ColumnType>],
    builtins: &'a [BuiltinFunctionOverload],
    control: &ProductionControl<'_>,
) -> Result<BorrowedMatch<'a>, SQLError> {
    select_local_builtin_in_catalog(
        name,
        binding,
        argument_names,
        argument_types,
        builtins,
        None,
        control,
    )
}

pub(in crate::type_resolution) fn select_local_builtin_in_catalog<'a>(
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_names: &[Option<String>],
    argument_types: &[Option<ColumnType>],
    builtins: &'a [BuiltinFunctionOverload],
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<BorrowedMatch<'a>, SQLError> {
    select_call_with_control(
        name,
        binding,
        RoutineCallDescriptor {
            argument_names,
            argument_types,
            explicit_variadic: false,
        },
        builtins,
        catalog,
        control,
    )
}

fn select_call_with_control<'a>(
    name: &str,
    binding: Option<&FunctionBinding>,
    call: RoutineCallDescriptor<'_>,
    builtins: &'a [BuiltinFunctionOverload],
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<BorrowedMatch<'a>, SQLError> {
    let RoutineCallDescriptor {
        argument_names,
        argument_types,
        explicit_variadic,
    } = call;
    control.check()?;
    if let Some(binding) = binding {
        if !binding.builtin {
            return Err(bound_function_resolution_error(binding));
        }
        for builtin in builtins {
            if builtin_binding_matches_with_control(builtin, binding, control)? {
                let matched = match_builtin(builtin, call, catalog, control)?
                    .ok_or_else(|| bound_function_resolution_error(binding))?;
                return Ok(BorrowedMatch {
                    builtin,
                    signature: matched,
                    explicit_variadic,
                });
            }
        }
        return Err(bound_function_resolution_error(binding));
    }
    let mut candidates = Candidates::new(control);
    for builtin in builtins {
        control.check()?;
        if builtin_name_matches(name, &builtin.name) {
            if let Some(signature) = match_builtin(builtin, call, catalog, control)? {
                candidates.push(BorrowedMatch {
                    builtin,
                    signature,
                    explicit_variadic,
                })?;
            }
        }
    }
    let mut candidates = candidates.finish();
    if candidates.values.is_empty() {
        return Err(function_resolution_error(
            "42883",
            name,
            argument_names,
            argument_types,
            "does not exist",
        ));
    }
    if !rank_function_matches_with_control(&mut candidates.values, argument_types, control)?
        || candidates.values.len() != 1
    {
        return Err(function_resolution_error(
            "42725",
            name,
            argument_names,
            argument_types,
            "is not unique",
        ));
    }
    let matched = candidates
        .values
        .pop()
        .ok_or_else(|| SQLError::Internal("resolved built-in candidate disappeared".into()))?;
    Ok(matched)
}

pub(in crate::type_resolution) struct BorrowedMatch<'a> {
    pub(in crate::type_resolution) builtin: &'a BuiltinFunctionOverload,
    signature: Produced<MatchedFunctionSignature>,
    explicit_variadic: bool,
}

impl RankedFunctionMatch for BorrowedMatch<'_> {
    fn is_variadic_expansion(&self) -> bool {
        self.builtin.variadic && !self.explicit_variadic
    }
    fn argument_types(&self) -> &[String] {
        &self.signature.argument_types
    }
    fn raw_exact_matches(&self) -> usize {
        self.signature.raw_exact_matches
    }
    fn exact_matches(&self) -> usize {
        self.signature.exact_matches
    }
    fn preferred_matches(&self) -> usize {
        self.signature.preferred_matches
    }
}

fn resolved(
    matched: BorrowedMatch<'_>,
    binding: Option<&FunctionBinding>,
    argument_types: &[Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<Produced<ResolvedFunctionOverload>, SQLError> {
    use crate::ast::ExpressionPseudoType as P;
    if matched
        .builtin
        .argument_types
        .iter()
        .any(|ty| matches!(ty, ColumnType::Pseudo(P::AnyRange | P::AnyMultiRange)))
        && argument_types.iter().all(Option::is_none)
    {
        return Err(crate::type_resolution::polymorphic_unknown());
    }
    let returns_operand = matches!(matched.builtin.dispatch, Some(crate::ast::FunctionDispatch::OperatorProcedure(oid))
        if crate::catalog::operators::procedure(oid).is_some_and(crate::catalog::operators::Procedure::returns_operand_type));
    let types = super::declared_argument_type_names(&matched.builtin.argument_types, control)?;
    let builtin_oid = match matched.builtin.oid {
        Some(oid) => Some(oid),
        None => crate::catalog::builtin_routines::declaration_oid(
            &matched.builtin.name,
            &types,
            control,
        )?,
    };
    let value_binding = match matched.builtin.dispatch {
        _ if returns_operand => {
            super::super::text_output::argument_types(argument_types, false, control)?
        }

        dispatch
            if matches!(dispatch, Some(crate::ast::FunctionDispatch::TextOutput(_)))
                || crate::catalog::builtin_routines::AGEFunction::bound(builtin_oid)
                    == Some(crate::catalog::builtin_routines::AGEFunction::Map) =>
        {
            super::super::text_output::argument_types(
                argument_types,
                matched.explicit_variadic,
                control,
            )?
        }
        _ => FunctionBinding::selected_keyword(binding, builtin_oid, control)?,
    };
    let (value_binding, value_memory) = value_binding.into_parts();
    let invocation = variadic::invocation(&matched, argument_types, control)?;
    let (invocation, invocation_memory) = invocation.into_parts();
    let name = control.copy_text(&matched.builtin.name)?;
    let output = if returns_operand {
        let mut types = argument_types
            .iter()
            .flatten()
            .map(crate::type_resolution::base_type);
        let first = types
            .next()
            .ok_or_else(crate::type_resolution::polymorphic_unknown)?;
        if types.any(|ty| ty != first) {
            return Err(function_resolution_error(
                "42883",
                &matched.builtin.name,
                &[],
                argument_types,
                "does not exist",
            ));
        }
        first
    } else {
        &matched.builtin.return_type
    };
    let return_type = output.clone_with_control(control)?;
    let (name, name_memory) = name.into_boxed_str(control)?.into_parts();
    let (return_type, return_memory) = return_type.into_parts();
    let (types, types_memory) = types.into_parts();
    control
        .finish(
            ResolvedFunctionOverload {
                binding: FunctionBinding {
                    object_id: None,
                    builtin_oid,
                    name,
                    argument_types: types,
                    builtin: true,
                    dispatch: matched.builtin.dispatch,
                    invocation,
                    value_binding,
                    resolution_error: None,
                    input_collation: None,
                },
                return_type,
                exact_matches: matched.signature.exact_matches,
                known_arguments: argument_types.iter().flatten().count(),
                preferred_matches: matched.signature.preferred_matches,
                precedes_pg_catalog: false,
            },
            control.combine(
                control.combine(invocation_memory, value_memory),
                control.combine(name_memory, control.combine(return_memory, types_memory)),
            ),
        )
        .map_err(Into::into)
}

#[cfg(test)]
mod tests;
