//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in strictness policy and structurally bound execution.

use uqa_core::Value;

use crate::ast::{FunctionBinding, FunctionDispatch};
use crate::error::{Result, SQLError};

use super::context::EvalContext;
use super::{scalar_array, scalar_postgres, scalar_range};
use crate::semantics::{lowercase_function_name, native_routine_candidate};

mod metadata;
pub(super) mod type_support;
pub use metadata::{BuiltinCallMetadata, PreparedBuiltinCalls};

#[expect(
    clippy::too_many_lines,
    reason = "builtin dispatch preserves arity, NULL, and error precedence"
)]
pub fn builtin_scalar_function_strictness(name: &str, argument_count: usize) -> Option<bool> {
    use crate::catalog::builtin_routines::{ARRAY_SAMPLE, POINT};
    let folded = lowercase_function_name(name);
    let local = native_routine_candidate(&folded);
    if let Some(operation) = crate::catalog::builtin_routines::NullCount::for_call(local, None) {
        return Some(operation.signature().strict);
    }
    for entry in [&ARRAY_SAMPLE, &POINT] {
        if entry.name == local && entry.argument_types.len() == argument_count {
            return Some(entry.strict);
        }
    }
    if let Some(signature) = crate::catalog::builtin_routines::ValueOutput::signature(
        native_routine_candidate(&folded),
        argument_count,
    ) {
        return Some(signature.strict);
    }
    if let Some(signature) =
        crate::catalog::builtin_routines::exact::ExactSignature::lookup(&folded, false)
    {
        return (argument_count == signature.entry.argument_types.len())
            .then_some(signature.entry.strict);
    }
    if let Some(signature) =
        crate::catalog::builtin_routines::StandardFunction::for_call(&folded, None, argument_count)
    {
        return Some(signature.entry.strict);
    }
    if let Some(signature) = crate::catalog::builtin_routines::datetime::DateTimeSignature::for_call(
        &folded,
        None,
        argument_count,
    ) {
        return Some(signature.entry.strict);
    }
    if crate::type_resolution::unbound_hash(&folded, argument_count).is_some() {
        return Some(true);
    }
    if let Some(function) = crate::catalog::builtin_routines::JSONFunction::lookup(&folded) {
        return ((function.entry.argument_types.len() - function.entry.default_arguments
            ..=function.entry.argument_types.len())
            .contains(&argument_count))
        .then_some(function.entry.strict);
    }
    if let Some(operation) = crate::catalog::builtin_routines::UnaryFunction::lookup(&folded) {
        let entry = operation.entry();
        return (argument_count == entry.argument_types.len()).then_some(entry.strict);
    }
    if let Some(sequence) = crate::catalog::builtin_routines::SequenceFunction::lookup(&folded) {
        return sequence.signature(argument_count).map(|entry| entry.strict);
    }
    if let Some(entry) =
        crate::catalog::builtin_routines::CatalogScalar::signature(&folded, None, argument_count)
    {
        return Some(entry.strict);
    }
    if let Some(function) = crate::catalog::builtin_routines::BackendFunction::lookup(&folded) {
        let entry = function.entry();
        return (entry.argument_types.len() == argument_count).then_some(entry.strict);
    }
    if let Some(kind) = crate::ast::ConditionalExpression::from_name(&folded) {
        return kind.accepts_arity(argument_count).then_some(false);
    }
    match native_routine_candidate(&folded) {
        "int4range" | "int8range" | "numrange" | "daterange" | "tsrange" | "tstzrange"
            if matches!(argument_count, 2 | 3) =>
        {
            Some(false)
        }
        "int4multirange" | "int8multirange" | "nummultirange" | "datemultirange"
        | "tsmultirange" | "tstzmultirange"
            if argument_count <= 1 =>
        {
            Some(true)
        }
        "multirange" if argument_count == 1 => Some(true),
        "int4range_subdiff" | "int8range_subdiff" | "numrange_subdiff" | "daterange_subdiff"
        | "tsrange_subdiff" | "tstzrange_subdiff"
            if argument_count == 2 =>
        {
            Some(true)
        }
        "concat_op" if argument_count == 2 => Some(false),
        "concat" | "format" => Some(false),
        "concat_ws" if argument_count >= 1 => Some(false),
        "pg_typeof" | "typeof" | "pg_collation_for" if argument_count == 1 => Some(false),
        "array_cat" | "array_append" | "array_prepend" | "array_remove" | "array_positions"
            if argument_count == 2 =>
        {
            Some(false)
        }
        "array_position" if matches!(argument_count, 2 | 3) => Some(false),
        "array_replace" if argument_count == 3 => Some(false),
        "array_fill" if matches!(argument_count, 2 | 3) => Some(false),
        "string_to_array" | "string_to_table" if matches!(argument_count, 2 | 3) => Some(false),
        "pg_char_to_encoding" | "pg_encoding_to_char" if argument_count == 1 => Some(true),
        "current_setting" if matches!(argument_count, 1 | 2) => Some(true),
        "set_config" if argument_count == 3 => Some(false),
        "pg_sleep" | "pg_sleep_for" | "pg_sleep_until" if argument_count == 1 => Some(true),
        "abs"
        | "acos"
        | "array_dims"
        | "array_ndims"
        | "array_reverse"
        | "ascii"
        | "asin"
        | "atan"
        | "bit_length"
        | "cardinality"
        | "casefold"
        | "cbrt"
        | "ceil"
        | "ceiling"
        | "char_length"
        | "character_length"
        | "chr"
        | "cos"
        | "cosh"
        | "degrees"
        | "exp"
        | "factorial"
        | "floor"
        | "gamma"
        | "initcap"
        | "isfinite"
        | "jsonb_pretty"
        | "justify_days"
        | "justify_hours"
        | "justify_interval"
        | "length"
        | "lgamma"
        | "ln"
        | "log10"
        | "log2"
        | "lower"
        | "md5"
        | "octet_length"
        | "radians"
        | "reverse"
        | "sign"
        | "sin"
        | "sinh"
        | "sqrt"
        | "tan"
        | "tanh"
        | "to_bin"
        | "to_hex"
        | "to_oct"
        | "upper"
        | "uuid_extract_timestamp"
        | "uuid_extract_version"
            if argument_count == 1 =>
        {
            Some(true)
        }
        "random" if argument_count == 2 => Some(true),
        "log" | "round" | "trunc" | "json_strip_nulls" | "jsonb_strip_nulls"
            if matches!(argument_count, 1 | 2) =>
        {
            Some(true)
        }
        "array_sort" if matches!(argument_count, 1..=3) => Some(true),
        "date_trunc" if matches!(argument_count, 2 | 3) => Some(true),
        "array_length" | "array_lower" | "array_upper" | "atan2" | "date_part" | "decode"
        | "encode" | "extract" | "get_byte" | "left" | "mod" | "power" | "pow" | "repeat"
        | "right" | "starts_with" | "strpos" | "to_char" | "to_number" | "trim_array"
        | "st_distance" | "st_within"
            if argument_count == 2 =>
        {
            Some(true)
        }
        "like_escape" if argument_count == 2 => Some(true),
        "similar_to_escape" if matches!(argument_count, 1 | 2) => Some(true),
        "like" | "ilike" | "similar_to" | "regex_match_op" | "regex_imatch_op"
            if argument_count == 2 =>
        {
            Some(true)
        }
        "like" | "ilike" | "similar_to" if argument_count == 3 => Some(false),
        "substr" | "lpad" | "rpad" if matches!(argument_count, 2 | 3) => Some(true),
        "regexp_count" if matches!(argument_count, 2..=4) => Some(true),
        "regexp_instr" if matches!(argument_count, 2..=7) => Some(true),
        "regexp_like" | "regexp_match" | "regexp_matches" | "regexp_split_to_array"
            if matches!(argument_count, 2 | 3) =>
        {
            Some(true)
        }
        "regexp_replace" if matches!(argument_count, 3..=6) => Some(true),
        "regexp_substr" if matches!(argument_count, 2..=6) => Some(true),
        "replace" | "split_part" | "translate" | "make_date" if argument_count == 3 => Some(true),
        "jsonb_set" | "jsonb_insert" if matches!(argument_count, 3 | 4) => Some(true),
        "json_extract_path"
        | "jsonb_extract_path"
        | "json_extract_path_text"
        | "jsonb_extract_path_text"
            if argument_count >= 2 =>
        {
            Some(true)
        }
        "json_contains" | "json_contained_by" | "json_delete_path" | "jsonpath_exists"
        | "jsonpath_match"
            if argument_count == 2 =>
        {
            Some(true)
        }
        "make_timestamp" if matches!(argument_count, 6 | 7) => Some(true),
        "make_interval" if argument_count <= 7 => Some(true),
        "width_bucket" if argument_count == 4 => Some(true),
        "st_dwithin" if matches!(argument_count, 2 | 3) => Some(true),
        _ => None,
    }
}

/// Return the `PostgreSQL` 18 strictness contract selected by a structural function binding. Parser-owned syntax and overload-specific built-ins must be classified by [`FunctionDispatch`], never by their diagnostic display label.
#[must_use]
pub fn bound_scalar_function_strictness(
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_count: usize,
) -> Option<bool> {
    let Some(binding) = binding else {
        return builtin_scalar_function_strictness(name, argument_count);
    };
    if let Some(sequence) =
        crate::catalog::builtin_routines::SequenceFunction::for_call(name, Some(binding))
    {
        return sequence.signature(argument_count).map(|entry| entry.strict);
    }
    if let Some(entry) = crate::catalog::builtin_routines::CatalogScalar::signature(
        name,
        Some(binding),
        argument_count,
    ) {
        return Some(entry.strict);
    }
    if let Some(dispatch) = binding.dispatch {
        return match dispatch {
            FunctionDispatch::XMLParse { .. } => Some(true),
            FunctionDispatch::ModelReport(_) => Some(false),
            FunctionDispatch::CatalogRecord(operation) => Some(operation.entry().strict),
            FunctionDispatch::Backend(function) => Some(function.entry().strict),
            FunctionDispatch::OperatorProcedure(oid) => {
                crate::catalog::operators::procedure(oid).map(|selected| selected.entry().strict)
            }
            FunctionDispatch::IndexBuildPhaseName => {
                Some(crate::catalog::access_methods::INDEX_BUILD_PHASE_NAME.strict)
            }
            FunctionDispatch::Concat { oid } => oid.map_or(Some(false), |oid| {
                crate::type_resolution::concatenation::selected(oid)
                    .map(|operator| operator.procedure().strict)
            }),
            FunctionDispatch::NumericOperator(_)
            | FunctionDispatch::CatalogBinary
            | FunctionDispatch::BinaryCast(_)
            | FunctionDispatch::InputOutputCast(_)
            | FunctionDispatch::TypeSupport { .. }
            | FunctionDispatch::ObjectPrivilege(_) => Some(true),
            FunctionDispatch::Pattern { .. } | FunctionDispatch::PatternEscape { .. } => Some(true),
            FunctionDispatch::Collate { .. } => None,
            FunctionDispatch::TextOutput(_) | FunctionDispatch::MergeAction => Some(false),
            FunctionDispatch::Conditional(kind) => {
                kind.accepts_arity(argument_count).then_some(false)
            }
            FunctionDispatch::Subscript
            | FunctionDispatch::FieldSelect
            | FunctionDispatch::BetweenSymmetric
            | FunctionDispatch::ToBinInt4
            | FunctionDispatch::ToBinInt8
            | FunctionDispatch::ToHexInt4
            | FunctionDispatch::ToHexInt8
            | FunctionDispatch::ToOctInt4
            | FunctionDispatch::ToOctInt8
            | FunctionDispatch::RandomInt4Range
            | FunctionDispatch::RandomInt8Range
            | FunctionDispatch::RandomNumericRange
            | FunctionDispatch::RegexSubstring
            | FunctionDispatch::SimilarSubstring
            | FunctionDispatch::ArraySortJSON
            | FunctionDispatch::JSONExtractPath { .. }
            | FunctionDispatch::JSONExtract { .. }
            | FunctionDispatch::Range { .. }
            | FunctionDispatch::DeclaredRange { .. } => Some(true),
            FunctionDispatch::ArraySubscripts
            | FunctionDispatch::AssignmentStore
            | FunctionDispatch::ArraySlices
            | FunctionDispatch::ArraySlicesWithBounds(_)
            | FunctionDispatch::CollationFor { .. }
            | FunctionDispatch::TypeOf { .. }
            | FunctionDispatch::ArrayConcat
            | FunctionDispatch::ArrayAppend
            | FunctionDispatch::ArrayPrepend
            | FunctionDispatch::Slice
            | FunctionDispatch::AnyOperator
            | FunctionDispatch::AllOperator
            | FunctionDispatch::ValueNullTest { .. }
            | FunctionDispatch::BooleanTest(_)
            | FunctionDispatch::DistinctNot
            | FunctionDispatch::RowDistinct
            | FunctionDispatch::ValueIsDistinct
            | FunctionDispatch::IsDistinct => Some(false),
            FunctionDispatch::Enum { operation, .. } => Some(operation.is_strict()),
            FunctionDispatch::NamedArgument | FunctionDispatch::VariadicArgument => None,
        };
    }
    if let Some(entry) = binding.scalar_source_entry() {
        return Some(entry.strict);
    }
    binding
        .builtin
        .then(|| builtin_scalar_function_strictness(&binding.name, argument_count))
        .flatten()
}

pub(super) fn eval_dispatched_builtin_with_control(
    binding: &FunctionBinding,
    dispatch: FunctionDispatch,
    evaluated: &[Value],
    control: &uqa_core::memory::ProductionControl<'_>,
    context: &EvalContext<'_>,
) -> Result<uqa_core::memory::Produced<Value>> {
    let collation = FunctionBinding::selected_input_collation(Some(binding));
    let catalog = context.engine.map(super::EngineValueCatalog);
    let catalog = catalog
        .as_ref()
        .map(|catalog| catalog as &dyn super::SQLValueCatalog);
    let input_collation = crate::catalog::collations::InputCollation::new(collation, catalog);
    if let Some(result) =
        eval_bound_value_operation(binding, dispatch, evaluated, context, catalog, control)
    {
        return result;
    }
    if let Some(result) = scalar_postgres::eval_dispatched_postgres_function_with_control(
        dispatch, evaluated, collation, catalog, control,
    ) {
        return result;
    }
    match dispatch {
        FunctionDispatch::XMLParse { document, .. } => {
            eval_xml_parse(document, evaluated, context, control)
        }
        FunctionDispatch::MergeAction => {
            crate::semantics::runtime_scalars::merge_action_value_with_control(
                evaluated.len(),
                context.row_lookup()?,
                control,
            )
        }
        FunctionDispatch::CollationFor {
            collation_oid,
            noncollatable_type_oid,
        } => super::collation_for::evaluate(
            collation_oid,
            noncollatable_type_oid,
            context.engine,
            control,
        ),
        FunctionDispatch::TypeOf { type_oid } => {
            Ok(control.finish(Value::Int(i64::from(type_oid)), control.empty_reservation())?)
        }
        FunctionDispatch::NumericOperator(_) | FunctionDispatch::CatalogBinary => {
            super::numeric_operator::eval_bound_operator_with_control(binding, evaluated, control)
        }
        cast @ (FunctionDispatch::BinaryCast(_) | FunctionDispatch::InputOutputCast(_)) => {
            let operation = cast.cast_operation().expect("cast dispatch");
            super::context::execute_cast(operation, evaluated, context.engine, control)
        }
        FunctionDispatch::TypeSupport {
            operation,
            type_oid,
        } => type_support::evaluate(operation, type_oid, evaluated, input_collation, control),
        FunctionDispatch::JSONExtractPath { as_text, jsonb } => {
            super::json::json_path_function_with_control(evaluated, as_text, jsonb, control)
        }
        FunctionDispatch::Concat { oid } => {
            super::concatenation::evaluate(binding, oid, evaluated, control, context)
        }
        FunctionDispatch::Pattern { operator, .. } => {
            super::pattern::evaluate(operator, evaluated, input_collation, control)
        }
        FunctionDispatch::PatternEscape { similar } => {
            super::pattern::escape(similar, evaluated, control)
        }
        FunctionDispatch::JSONExtract { as_text, path } => {
            super::json::json_extract_operator_with_control(evaluated, as_text, path, control)
        }
        FunctionDispatch::ArraySortJSON => {
            scalar_array::eval_dispatched_json_array_sort_with_control(evaluated, control, catalog)
        }
        FunctionDispatch::ArrayConcat => scalar_array::concatenate_values(evaluated, control),
        FunctionDispatch::ArrayAppend => {
            scalar_array::extend_array(scalar_array::ArrayEnd::Back, evaluated, control)
        }
        FunctionDispatch::ArrayPrepend => {
            scalar_array::extend_array(scalar_array::ArrayEnd::Front, evaluated, control)
        }
        // Catalog-free evaluation: comparisons use label keys; label lookups report the missing catalog.
        FunctionDispatch::Enum {
            operation,
            type_oid,
        } => super::enums::enum_function_value_with_control(
            None, operation, type_oid, evaluated, None, control,
        ),
        FunctionDispatch::NamedArgument | FunctionDispatch::VariadicArgument => Err(
            SQLError::Internal("call-argument syntax marker reached scalar execution".into()),
        ),
        _ => Err(SQLError::Internal(format!(
            "{} has no scalar executor",
            dispatch.label()
        ))),
    }
}

fn eval_xml_parse(
    document: bool,
    evaluated: &[Value],
    context: &EvalContext<'_>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<Value>> {
    let [input] = evaluated else {
        return Err(SQLError::Internal("invalid XMLPARSE arguments".into()));
    };
    super::casting::parse_xml(
        input,
        None,
        crate::xml::XMLOption::explicit(document),
        control,
        |notice| {
            if let Some(engine) = context.engine {
                engine.sql_notice(notice);
            }
        },
    )
}

fn eval_bound_value_operation(
    binding: &FunctionBinding,
    dispatch: FunctionDispatch,
    evaluated: &[Value],
    context: &EvalContext<'_>,
    catalog: Option<&dyn super::SQLValueCatalog>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Option<Result<uqa_core::memory::Produced<Value>>> {
    match dispatch {
        FunctionDispatch::Range { .. } | FunctionDispatch::DeclaredRange { .. } => {
            Some(scalar_range::selected(
                binding,
                dispatch,
                evaluated,
                context.engine,
                catalog,
                control,
            ))
        }
        FunctionDispatch::Conditional(kind) => Some(super::scalar_core::selection_with_context(
            kind,
            evaluated,
            control,
            context,
            binding.operator_oid(),
            binding.input_collation,
        )),
        FunctionDispatch::OperatorProcedure(oid) => Some(super::numeric_operator::eval_procedure(
            oid, binding, evaluated, context, control,
        )),
        // Input evaluation precedes descriptor changes and their diagnostics.
        FunctionDispatch::FieldSelect => binding.composite_field().map(|field| {
            super::composites::fields::select_with_control(
                field,
                evaluated,
                context.engine,
                control,
            )
        }),
        FunctionDispatch::AssignmentStore => Some(eval_assignment_arguments(
            binding, evaluated, catalog, control,
        )),
        FunctionDispatch::TextOutput(operation) => Some(super::text_output::evaluate(
            operation,
            binding,
            evaluated,
            context.engine,
            control,
        )),
        _ => None,
    }
}

fn eval_assignment_arguments(
    binding: &FunctionBinding,
    evaluated: &[Value],
    catalog: Option<&dyn super::SQLValueCatalog>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<Value>> {
    let assignment = binding
        .assignment()
        .ok_or_else(|| SQLError::Internal("partial assignment lost its bound path".into()))?;
    crate::assignment::path::evaluate(assignment, evaluated.len(), catalog, control, |index| {
        Ok(&evaluated[index])
    })
}
