//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bound comparison syntax uses shared SQL comparison and native array traversal owners.

use super::super::{
    eval_comparison_truth_with_engine, eval_value_comparison_truth_with_engine, EvalContext,
};
use crate::{
    ast::{BinaryOp, BooleanTest, FunctionDispatch, Quantifier},
    catalog::collations::CollationSelection,
    error::{Result, SQLError},
};
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};

/// Evaluate Boolean nodes synthesized by DISTINCT syntax. Unlike written Boolean contexts, their already-Boolean field comparisons may contain set-returning inputs. Row comparisons retain `PostgreSQL`'s left-to-right short circuit.
pub fn eval_distinct_boolean(
    dispatch: FunctionDispatch,
    count: usize,
    mut evaluate: impl FnMut(usize) -> Result<Value>,
) -> Option<Result<Value>> {
    match dispatch {
        FunctionDispatch::DistinctNot => Some((|| {
            if count != 1 {
                return Err(SQLError::Internal(
                    "distinct negation takes one comparison".into(),
                ));
            }
            match evaluate(0)? {
                Value::Bool(value) => Ok(Value::Bool(!value)),
                _ => Err(SQLError::Internal(
                    "distinct comparison must be Boolean".into(),
                )),
            }
        })()),
        FunctionDispatch::RowDistinct => Some((|| {
            for position in 0..count {
                match evaluate(position)? {
                    Value::Bool(true) => return Ok(Value::Bool(true)),
                    Value::Bool(false) => {}
                    _ => {
                        return Err(SQLError::Internal(
                            "distinct comparison must be Boolean".into(),
                        ))
                    }
                }
            }
            Ok(Value::Bool(false))
        })()),
        _ => None,
    }
}

#[cfg(test)]
pub(super) fn evaluate(
    dispatch: FunctionDispatch,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    evaluate_with_context(
        dispatch,
        args,
        control,
        &EvalContext::new(None, &[]),
        None,
        None,
        None,
    )
}

pub(in crate::expr) fn evaluate_with_context(
    dispatch: FunctionDispatch,
    args: &[Value],
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
    operator: Option<std::num::NonZeroU32>,
    collation: Option<CollationSelection>,
    selected: Option<crate::ast::ArrayOperator>,
) -> Option<Result<Produced<Value>>> {
    if let Some(result) =
        eval_distinct_boolean(dispatch, args.len(), |index| Ok(args[index].clone()))
    {
        return Some(
            result.and_then(|value| Ok(control.finish(value, control.empty_reservation())?)),
        );
    }
    let result = match dispatch {
        FunctionDispatch::AnyOperator => any_all(
            args,
            Quantifier::Any,
            control,
            context,
            operator,
            collation,
            selected,
        ),
        FunctionDispatch::AllOperator => any_all(
            args,
            Quantifier::All,
            control,
            context,
            operator,
            collation,
            selected,
        ),
        FunctionDispatch::IsDistinct | FunctionDispatch::ValueIsDistinct => {
            is_distinct(args, control, context, operator, collation)
        }
        FunctionDispatch::ValueNullTest { negated } => {
            let [value] = args else {
                return Some(Err(SQLError::Internal(
                    "outer NULL test takes one input".into(),
                )));
            };
            Ok(Value::Bool(matches!(value, Value::Null) != negated))
        }
        FunctionDispatch::BooleanTest(test) => boolean_test(test, args),
        FunctionDispatch::BetweenSymmetric => between_symmetric(args, control, context, collation),
        _ => return None,
    };
    Some(result.and_then(|value| Ok(control.finish(value, control.empty_reservation())?)))
}

fn boolean_test(test: BooleanTest, args: &[Value]) -> Result<Value> {
    let [value] = args else {
        return Err(SQLError::Internal("Boolean test takes one input".into()));
    };
    let input = match value {
        Value::Bool(value) => Some(*value),
        Value::Null => None,
        _ => {
            return Err(SQLError::Internal(
                "Boolean test received an untyped input".into(),
            ))
        }
    };
    Ok(Value::Bool(match test {
        BooleanTest::IsTrue => input == Some(true),
        BooleanTest::IsNotTrue => input != Some(true),
        BooleanTest::IsFalse => input == Some(false),
        BooleanTest::IsNotFalse => input != Some(false),
        BooleanTest::IsUnknown => input.is_none(),
        BooleanTest::IsNotUnknown => input.is_some(),
    }))
}

fn any_all(
    args: &[Value],
    quantifier: Quantifier,
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
    operator: Option<std::num::NonZeroU32>,
    collation: Option<CollationSelection>,
    selected: Option<crate::ast::ArrayOperator>,
) -> Result<Value> {
    control.check()?;
    if args.len() != 3 {
        return Err(SQLError::TypeMismatch("ANY/ALL takes 3 args".into()));
    }
    let Some(array) = args[1].array_view() else {
        if matches!(args[1], Value::Null) {
            return Ok(Value::Null);
        }
        return Err(SQLError::TypeMismatch("ANY/ALL requires an array".into()));
    };
    enum ElementTest<'a> {
        Native(BinaryOp),
        Builtin(&'a crate::ast::FunctionBinding),
        Procedure(&'a crate::expr::value_catalog::DeclaredComparison<'a>),
    }
    let procedure;
    let bound;
    let test = if let Some(implementation) = selected {
        if let Some(op) = implementation.comparison() {
            ElementTest::Native(op.binary().with_input_collation(collation))
        } else {
            let catalog = context.engine.map(crate::expr::EngineValueCatalog);
            let catalog = catalog
                .as_ref()
                .map(|catalog| catalog as &dyn crate::expr::SQLValueCatalog);
            bound = implementation.scalar_test(catalog, collation, control)?;
            let crate::ir::BoundSubqueryTest::Function { binding, .. } = &*bound else {
                return Err(SQLError::Internal(
                    "array predicate has no scalar procedure".into(),
                ));
            };
            ElementTest::Builtin(binding)
        }
    } else if let Some(oid) = operator {
        procedure = crate::expr::value_catalog::DeclaredComparison::select(
            oid, context, collation, control,
        )?;
        ElementTest::Procedure(&procedure)
    } else {
        let Value::Str(token) = &args[2] else {
            return Err(SQLError::Internal("missing array operator token".into()));
        };
        let input = crate::type_resolution::BinaryOperatorInput::from_token(token);
        let op = crate::ast::ComparisonOperator::from_symbol(input.name())
            .ok_or_else(|| SQLError::Unsupported(format!("operator `{token}` with ANY/ALL")))?
            .binary()
            .with_input_collation(collation);
        ElementTest::Native(op)
    };
    let mut truth = crate::expr::QuantifiedTruth::new(quantifier);
    let mut elements = array.elements_with_control(control)?;
    while let Some(item) = elements.next_element()? {
        let value = match &test {
            ElementTest::Native(op) => compare_value(*op, &args[0], item, control, context, 0)?,
            ElementTest::Procedure(procedure) => procedure.evaluate(&args[0], item, control)?,
            ElementTest::Builtin(binding) => crate::expr::invoke_builtin_comparison(
                binding,
                control.copy_value(&args[0])?,
                item,
                control,
                context,
            )?,
        };
        if truth.observe(value).is_break() {
            break;
        }
    }
    Ok(truth.value().map_or(Value::Null, Value::Bool))
}

fn is_distinct(
    args: &[Value],
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
    operator: Option<std::num::NonZeroU32>,
    collation: Option<CollationSelection>,
) -> Result<Value> {
    control.check()?;
    let [left, right] = args else {
        return Err(SQLError::TypeMismatch(
            "IS DISTINCT FROM takes 2 args".into(),
        ));
    };
    let distinct = match (left, right) {
        (Value::Null, Value::Null) => false,
        (Value::Null, _) | (_, Value::Null) => true,
        (left, right) => {
            if let Some(oid) = operator {
                let procedure = crate::expr::value_catalog::DeclaredComparison::select(
                    oid, context, collation, control,
                )?;
                return Ok(procedure
                    .evaluate(left, right, control)?
                    .map_or(Value::Null, |equal| Value::Bool(!equal)));
            }
            compare_value(
                BinaryOp::Equal.with_input_collation(collation),
                left,
                right,
                control,
                context,
                0,
            )? != Some(true)
        }
    };
    Ok(Value::Bool(distinct))
}

fn between_symmetric(
    args: &[Value],
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
    collation: Option<CollationSelection>,
) -> Result<Value> {
    control.check()?;
    let [value, low, high] = args else {
        return Err(SQLError::TypeMismatch(
            "BETWEEN SYMMETRIC takes 3 args".into(),
        ));
    };
    let forward = between(value, low, high, control, context, 0, collation)?;
    if forward == Value::Bool(true) {
        return Ok(forward);
    }
    let backward = between(value, high, low, control, context, 2, collation)?;
    Ok(match (forward, backward) {
        (Value::Bool(true), _) | (_, Value::Bool(true)) => Value::Bool(true),
        (Value::Null, _) | (_, Value::Null) => Value::Null,
        _ => Value::Bool(false),
    })
}

fn between(
    value: &Value,
    low: &Value,
    high: &Value,
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
    slot: usize,
    collation: Option<CollationSelection>,
) -> Result<Value> {
    let ge = compare(
        BinaryOp::GreaterEqual.with_input_collation(collation),
        value,
        low,
        control,
        context,
        slot,
    )?;
    if ge == Some(false) {
        return Ok(Value::Bool(false));
    }
    let le = compare(
        BinaryOp::LessEqual.with_input_collation(collation),
        value,
        high,
        control,
        context,
        slot + 1,
    )?;
    Ok(match (ge, le) {
        (_, Some(false)) => Value::Bool(false),
        (Some(true), Some(true)) => Value::Bool(true),
        _ => Value::Null,
    })
}

fn compare(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
    slot: usize,
) -> Result<Option<bool>> {
    eval_comparison_truth_with_engine(
        op,
        left,
        right,
        control,
        context.engine,
        context.enum_comparison_state_at(slot),
    )
}

fn compare_value(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
    slot: usize,
) -> Result<Option<bool>> {
    eval_value_comparison_truth_with_engine(
        op,
        left,
        right,
        control,
        context.engine,
        context.enum_comparison_state_at(slot),
    )
}

#[cfg(test)]
mod tests;
