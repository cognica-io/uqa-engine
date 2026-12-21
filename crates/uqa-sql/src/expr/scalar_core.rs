//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Core control, string, regex, and basic numeric built-ins.

use crate::{
    ast::BinaryOp,
    catalog::collations::CollationSelection,
    error::{Result, SQLError},
    expr::{eval_value_comparison_truth_with_engine, EvalContext},
};
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};

mod numeric;
pub(super) use numeric::exact;
mod text;
pub(super) use text::{concatenate_text, standard};

/// Whether a built-in call by this name reads its input collation without a registered catalog signature that would bind it. Analysis keeps such a call bound by name, so its selection reaches execution; the case-mapping functions and pattern operators already keep their selected bindings.
pub(crate) fn binds_input_collation_by_name(name: &str) -> bool {
    if matches!(
        crate::catalog::builtin_routines::StandardFunction::parsed(
            name.strip_prefix("pg_catalog.").unwrap_or(name)
        ),
        Some(crate::ast::FunctionCallSyntax::Position)
    ) {
        return true;
    }
    matches!(
        name.strip_prefix("pg_catalog.").unwrap_or(name),
        "starts_with"
            | "replace"
            | "strpos"
            | "split_part"
            | "string_to_array"
            | "regexp_count"
            | "regexp_instr"
            | "regexp_like"
            | "regexp_match"
            | "regexp_matches"
            | "regexp_replace"
            | "regexp_split_to_array"
            | "regexp_split_to_table"
            | "regexp_substr"
    )
}

/// Built-ins whose results or diagnostics depend on the call's input collation (`PostgreSQL`'s `inputcollid`). `collation` is zero when analysis found the input collation indeterminate.
pub(super) fn eval_collated_functions_with_control<'a>(
    name: &str,
    args: &[Value],
    collation: impl Into<crate::catalog::collations::InputCollation<'a>>,
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    let collation = collation.into();
    if let Some(call) =
        crate::catalog::builtin_routines::StandardFunction::native(name, None, args.len())
            .filter(|call| call.syntax == crate::ast::FunctionCallSyntax::Position)
    {
        return Some(standard(call, args, None, collation.oid, control));
    }
    if matches!(
        name,
        "hashtext" | "hashtextextended" | "hashbpchar" | "hashbpcharextended"
    ) {
        return Some(super::hashing::text_hash(name, args, collation, control));
    }
    if matches!(
        name,
        "upper"
            | "lower"
            | "casefold"
            | "initcap"
            | "like"
            | "ilike"
            | "starts_with"
            | "replace"
            | "strpos"
            | "split_part"
            | "string_to_array"
    ) {
        return Some(
            control
                .check()
                .map_err(SQLError::from)
                .and_then(|()| text::evaluate_collated(name, args, collation, control)),
        );
    }
    super::regex::evaluate(name, args, collation, control)
}

pub(super) fn eval_core_functions_with_control(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    if let Some(result) = super::collation::unicode_call(name, None, args.iter(), control) {
        return Some(result);
    }
    if let Some(call) =
        crate::catalog::builtin_routines::StandardFunction::native(name, None, args.len())
    {
        return Some(standard(
            call,
            args,
            None,
            crate::ast::FunctionBinding::selected_input_collation(None),
            control,
        ));
    }
    let integral = matches!(args, [Value::Int(_), Value::Int(_)]);
    if let Some(signature) =
        crate::catalog::builtin_routines::exact::ExactSignature::lookup(name, integral)
    {
        return Some(match args {
            [left, right] => exact(signature, left, right, control),
            _ => Err(SQLError::TypeMismatch(format!("{name} takes 2 args"))),
        });
    }
    let evaluate = match name {
        "concat" | "concat_ws" => concat,
        "abs" | "round" | "ceil" | "ceiling" | "floor" | "power" | "pow" | "sqrt" | "mod" => {
            numeric::evaluate
        }
        "length" | "char_length" | "character_length" | "octet_length" | "reverse"
        | "concat_op" | "replace" | "substr" | "left" | "right" | "starts_with" | "strpos"
        | "ascii" | "chr" | "like_escape" | "similar_to_escape" => text::evaluate,
        _ => return None,
    };
    Some(
        control
            .check()
            .map_err(SQLError::from)
            .and_then(|()| evaluate(name, args, control)),
    )
}

fn plain(value: Value, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    Ok(control.finish(value, control.empty_reservation())?)
}

fn string(value: Produced<String>, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    let (value, memory) = value.into_parts();
    Ok(control.finish(Value::Str(value), memory)?)
}

/// Evaluate a conditional represented by an unbound scalar name. Only its full, unqualified spelling denotes parser syntax.
pub(super) fn unbound_selection(
    identity: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
    collation: u32,
) -> Option<Result<Produced<Value>>> {
    let kind = crate::ast::ConditionalExpression::from_name(identity)?;
    Some(selection_with_context(
        kind,
        args,
        control,
        context,
        None,
        CollationSelection::from_oid(collation),
    ))
}

pub(super) fn selection_with_context(
    kind: crate::ast::ConditionalExpression,
    args: &[Value],
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
    operator: Option<std::num::NonZeroU32>,
    collation: Option<CollationSelection>,
) -> Result<Produced<Value>> {
    use crate::ast::ConditionalExpression as C;
    control.check()?;
    let selected = match kind {
        C::Coalesce => {
            let mut selected = &Value::Null;
            for value in args {
                control.check()?;
                if !matches!(value, Value::Null) {
                    selected = value;
                    break;
                }
            }
            selected
        }
        C::NullIf => {
            if args.len() != 2 {
                return Err(SQLError::TypeMismatch("nullif takes 2 args".into()));
            }
            let equal = if let Some(oid) = operator {
                let procedure = crate::expr::value_catalog::DeclaredComparison::select(
                    oid, context, collation, control,
                )?;
                procedure.evaluate(&args[0], &args[1], control)?
            } else {
                eval_value_comparison_truth_with_engine(
                    BinaryOp::Equal.with_input_collation(collation),
                    &args[0],
                    &args[1],
                    control,
                    context.engine,
                    None,
                )?
            };
            if equal == Some(true) {
                &Value::Null
            } else {
                &args[0]
            }
        }
        C::Greatest | C::Least => {
            let op = if kind == C::Greatest {
                BinaryOp::Less
            } else {
                BinaryOp::Greater
            }
            .with_input_collation(collation);
            let mut selected: Option<&Value> = None;
            for value in args {
                control.check()?;
                if matches!(value, Value::Null) {
                    continue;
                }
                selected = Some(match selected {
                    None => value,
                    Some(previous) => {
                        if eval_value_comparison_truth_with_engine(
                            op,
                            previous,
                            value,
                            control,
                            context.engine,
                            context.enum_comparison_state(),
                        )? == Some(true)
                        {
                            value
                        } else {
                            previous
                        }
                    }
                });
            }
            selected.unwrap_or(&Value::Null)
        }
    };
    Ok(control.copy_value(selected)?)
}

fn concat(name: &str, args: &[Value], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    concatenate(
        &super::text_output::Arguments::untyped(args),
        name == "concat_ws",
        control,
    )
}

pub(super) fn concatenate(
    arguments: &super::text_output::Arguments<'_>,
    with_separator: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let separator = if with_separator {
        let value = arguments
            .get(0, control)?
            .ok_or_else(|| SQLError::TypeMismatch("concat_ws needs separator".into()))?;
        if matches!(value, Value::Null) {
            return plain(Value::Null, control);
        }
        Some(arguments.text(0, value, control)?)
    } else {
        None
    };
    let mut output = super::text_size::TextBuffer::new(control);
    let mut first = true;
    let mut index = usize::from(with_separator);
    while let Some(value) = arguments.get(index, control)? {
        control.check()?;
        if !matches!(value, Value::Null) {
            if !first {
                if let Some(separator) = &separator {
                    output.push_str(separator)?;
                }
            }
            output.push_str(&arguments.text(index, value, control)?)?;
            first = false;
        }
        index += 1;
    }
    string(output.finish()?, control)
}

#[cfg(test)]
mod tests;
