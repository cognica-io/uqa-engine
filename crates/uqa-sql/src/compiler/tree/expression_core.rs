//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Core expression dispatch, indirection, sublinks, and CASE lowering.

use super::{
    compile_a_expr, compile_bool_expr, compile_column_ref, compile_const, compile_func_call,
    compile_null_test, compile_select, compile_type_cast, extract_strings, Expr, Node, NodeEnum,
    Result, SQLError, Value,
};
use crate::ast::{ConditionalExpression, FunctionBinding, FunctionDispatch};

pub(super) fn compile_collation_name(parts: &[Node]) -> Result<String> {
    Ok(extract_strings(parts)?
        .iter()
        .map(|part| crate::expr::quote_ident(part))
        .collect::<Vec<_>>()
        .join("."))
}

/// Mark a dedicated `PostgreSQL` syntax expression as a polymorphic built-in call; the empty argument signature is inferred from the expression operands instead of representing a fixed overload.
pub(super) fn builtin_syntax_call(kind: ConditionalExpression, args: Vec<Expr>) -> Expr {
    Expr::Func {
        order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
        binding: Some(FunctionBinding::dispatched(FunctionDispatch::Conditional(
            kind,
        ))),
        name: kind.name().into(),
        args,
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    }
}

/// Lower parser-owned syntax to a structurally tagged executor call. The label stored in `name` is diagnostic only and can never collide with a SQL routine identity.
pub(super) fn dispatched_call(dispatch: FunctionDispatch, args: Vec<Expr>) -> Expr {
    let binding = FunctionBinding::dispatched(dispatch);
    Expr::Func {
        order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
        name: binding.name.to_string(),
        binding: Some(binding),
        args,
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "ordered PostgreSQL lowering preserves syntax and error precedence"
)]
pub(in crate::compiler) fn compile_expr(node: &Node) -> Result<Expr> {
    let Some(inner) = node.node.as_ref() else {
        return Err(SQLError::Internal("missing expr node".into()));
    };
    match inner {
        NodeEnum::SetToDefault(_) => Ok(Expr::Default),
        NodeEnum::AConst(c) => compile_const(c),
        NodeEnum::ColumnRef(c) => compile_column_ref(c),
        NodeEnum::ParamRef(p) => {
            let index = usize::try_from(p.number).map_err(|_| {
                SQLError::Internal(format!(
                    "parameter index must be positive, got {}",
                    p.number
                ))
            })?;
            if index == 0 {
                return Err(SQLError::Internal(
                    "parameter index must be greater than zero".into(),
                ));
            }
            Ok(Expr::Param(index))
        }
        NodeEnum::FuncCall(f) => compile_func_call(f),
        NodeEnum::NamedArgExpr(arg) => {
            if arg.name.is_empty() {
                return Err(SQLError::Internal(
                    "NamedArgExpr without an argument name".into(),
                ));
            }
            let Some(value_node) = arg.arg.as_ref() else {
                return Err(SQLError::Internal("NamedArgExpr without value".into()));
            };
            Ok(dispatched_call(
                FunctionDispatch::NamedArgument,
                vec![
                    Expr::Literal(Value::Str(arg.name.clone())),
                    compile_expr(value_node)?,
                ],
            ))
        }
        NodeEnum::AArrayExpr(a) => {
            let elements: Vec<Expr> = a
                .elements
                .iter()
                .map(compile_expr)
                .collect::<Result<Vec<_>>>()?;
            Ok(Expr::Array(elements))
        }
        NodeEnum::TypeCast(tc) => compile_type_cast(tc),
        NodeEnum::CollateClause(clause) => {
            let argument = clause
                .arg
                .as_deref()
                .ok_or_else(|| SQLError::Internal("COLLATE without an argument".into()))?;
            let name = compile_collation_name(&clause.collname)?;
            Ok(dispatched_call(
                FunctionDispatch::Collate { oid: None },
                vec![compile_expr(argument)?, Expr::Literal(Value::Str(name))],
            ))
        }
        NodeEnum::AExpr(a) => compile_a_expr(a),
        NodeEnum::SqlvalueFunction(svf) => compile_sql_value_function(svf),
        NodeEnum::MergeSupportFunc(_) => {
            Ok(dispatched_call(FunctionDispatch::MergeAction, Vec::new()))
        }
        NodeEnum::BoolExpr(b) => compile_bool_expr(b),
        NodeEnum::BooleanTest(test) => compile_boolean_test(test),
        NodeEnum::NullTest(n) => compile_null_test(n),
        NodeEnum::CaseExpr(c) => compile_case_expr(c),
        NodeEnum::CoalesceExpr(ce) => {
            if ce.args.is_empty() {
                return Err(SQLError::Internal("COALESCE without arguments".into()));
            }
            let args: Vec<Expr> = ce
                .args
                .iter()
                .map(compile_expr)
                .collect::<Result<Vec<_>>>()?;
            Ok(builtin_syntax_call(ConditionalExpression::Coalesce, args))
        }
        NodeEnum::MinMaxExpr(me) => {
            use pg_query::protobuf::MinMaxOp;
            let kind = match me.op() {
                MinMaxOp::IsGreatest => ConditionalExpression::Greatest,
                MinMaxOp::IsLeast => ConditionalExpression::Least,
                _ => {
                    return Err(SQLError::Unsupported(format!(
                        "MinMaxExpr op {:?}",
                        me.op()
                    )));
                }
            };
            let args: Vec<Expr> = me
                .args
                .iter()
                .map(compile_expr)
                .collect::<Result<Vec<_>>>()?;
            if args.is_empty() {
                return Err(SQLError::Internal(format!(
                    "{} without arguments",
                    kind.name().to_ascii_uppercase()
                )));
            }
            Ok(builtin_syntax_call(kind, args))
        }
        NodeEnum::SubLink(sl) => compile_sublink(sl),
        NodeEnum::RowExpr(row) => {
            let elements: Vec<Expr> = row
                .args
                .iter()
                .map(compile_expr)
                .collect::<Result<Vec<_>>>()?;
            Ok(Expr::Row(elements))
        }
        NodeEnum::AIndirection(ind) => compile_indirection(ind),
        other => Err(SQLError::Unsupported(format!("expression form: {other:?}"))),
    }
}

fn compile_boolean_test(test: &pg_query::protobuf::BooleanTest) -> Result<Expr> {
    use crate::ast::BooleanTest;
    use pg_query::protobuf::BoolTestType;
    let kind = match test.booltesttype() {
        BoolTestType::IsTrue => BooleanTest::IsTrue,
        BoolTestType::IsNotTrue => BooleanTest::IsNotTrue,
        BoolTestType::IsFalse => BooleanTest::IsFalse,
        BoolTestType::IsNotFalse => BooleanTest::IsNotFalse,
        BoolTestType::IsUnknown => BooleanTest::IsUnknown,
        BoolTestType::IsNotUnknown => BooleanTest::IsNotUnknown,
        other => {
            return Err(SQLError::Internal(format!(
                "invalid Boolean test {other:?}"
            )))
        }
    };
    let argument = test
        .arg
        .as_deref()
        .ok_or_else(|| SQLError::Internal("Boolean test without an argument".into()))?;
    Ok(dispatched_call(
        FunctionDispatch::BooleanTest(kind),
        vec![compile_expr(argument)?],
    ))
}

/// `expr[i]`, `expr[lo:hi]`, and chains thereof. The complete array-indirection group is lowered as one operation because `PostgreSQL` resolves all dimensions together and treats every dimension as a slice when any dimension contains a colon.
#[expect(
    clippy::too_many_lines,
    reason = "ordered PostgreSQL lowering preserves syntax and error precedence"
)]
pub(in crate::compiler) fn compile_indirection(
    ind: &pg_query::protobuf::AIndirection,
) -> Result<Expr> {
    let base = ind
        .arg
        .as_deref()
        .ok_or_else(|| SQLError::Internal("AIndirection without base".into()))?;
    let mut current = compile_expr(base)?;
    if ind.indirection.is_empty() {
        return Err(SQLError::Internal(
            "AIndirection without indirection steps".into(),
        ));
    }
    let mut position = 0;
    while position < ind.indirection.len() {
        let step = &ind.indirection[position];
        let inner = step
            .node
            .as_ref()
            .ok_or_else(|| SQLError::Internal("indirection contains an empty step".into()))?;
        match inner {
            NodeEnum::AIndices(_) => {
                let start = position;
                while position < ind.indirection.len()
                    && matches!(
                        ind.indirection[position].node.as_ref(),
                        Some(NodeEnum::AIndices(_))
                    )
                {
                    position += 1;
                }
                let indices = &ind.indirection[start..position];
                let has_slice = indices.iter().any(|step| {
                    matches!(
                        step.node.as_ref(),
                        Some(NodeEnum::AIndices(index)) if index.is_slice
                    )
                });
                let mut args = vec![current];
                let mut omitted = crate::ast::ArraySliceBounds::default();
                for (dimension, step) in indices.iter().enumerate() {
                    let Some(NodeEnum::AIndices(index)) = step.node.as_ref() else {
                        return Err(SQLError::Internal("invalid array indirection group".into()));
                    };
                    if has_slice {
                        omitted.omit(
                            dimension,
                            index.is_slice && index.lidx.is_none(),
                            index.uidx.is_none(),
                        );
                        let lower = if index.is_slice {
                            index
                                .lidx
                                .as_deref()
                                .map(compile_expr)
                                .transpose()?
                                .unwrap_or(Expr::Literal(Value::Null))
                        } else {
                            Expr::Literal(Value::Int(1))
                        };
                        let upper = index
                            .uidx
                            .as_deref()
                            .map(compile_expr)
                            .transpose()?
                            .unwrap_or(Expr::Literal(Value::Null));
                        args.push(lower);
                        args.push(upper);
                    } else {
                        args.push(
                            index
                                .uidx
                                .as_deref()
                                .map(compile_expr)
                                .transpose()?
                                .ok_or_else(|| {
                                    SQLError::Internal("subscript without index".into())
                                })?,
                        );
                    }
                }
                current = dispatched_call(
                    if has_slice {
                        FunctionDispatch::ArraySlicesWithBounds(omitted)
                    } else {
                        FunctionDispatch::ArraySubscripts
                    },
                    args,
                );
                continue;
            }
            NodeEnum::String(field) => {
                if field.sval.is_empty() {
                    return Err(SQLError::Internal(
                        "indirection contains an empty field name".into(),
                    ));
                }
                // `(composite).field`: a composite value's field, or a document map's key.
                current = dispatched_call(
                    FunctionDispatch::FieldSelect,
                    vec![current, Expr::Literal(Value::Str(field.sval.clone()))],
                );
            }
            other => {
                return Err(SQLError::Unsupported(format!(
                    "indirection step: {other:?}"
                )));
            }
        }
        position += 1;
    }
    Ok(current)
}

pub(in crate::compiler) fn compile_sql_value_function(
    svf: &pg_query::protobuf::SqlValueFunction,
) -> Result<Expr> {
    use pg_query::protobuf::SqlValueFunctionOp;
    let name = match svf.op() {
        SqlValueFunctionOp::SvfopCurrentDate => "current_date",
        SqlValueFunctionOp::SvfopCurrentTimestamp | SqlValueFunctionOp::SvfopCurrentTimestampN => {
            "current_timestamp"
        }
        SqlValueFunctionOp::SvfopLocaltimestamp | SqlValueFunctionOp::SvfopLocaltimestampN => {
            "localtimestamp"
        }
        SqlValueFunctionOp::SvfopCurrentTime | SqlValueFunctionOp::SvfopCurrentTimeN => {
            "current_time"
        }
        SqlValueFunctionOp::SvfopLocaltime | SqlValueFunctionOp::SvfopLocaltimeN => "localtime",
        SqlValueFunctionOp::SvfopCurrentSchema => "current_schema",
        SqlValueFunctionOp::SvfopCurrentCatalog => "current_database",
        SqlValueFunctionOp::SvfopCurrentUser
        | SqlValueFunctionOp::SvfopCurrentRole
        | SqlValueFunctionOp::SvfopUser => "current_user",
        SqlValueFunctionOp::SvfopSessionUser => "session_user",
        other => {
            return Err(SQLError::Unsupported(format!(
                "SQL value function {other:?}"
            )));
        }
    };
    // SQL value syntax cannot select a user overload, but fixed built-ins must retain the registry's canonical identity.
    let binding = crate::type_resolution::resolve_fixed_syntax_binding_with_control(
        name,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    .map_or_else(
        || FunctionBinding {
            object_id: None,
            name: name.into(),
            argument_types: Vec::new(),
            builtin: true,
            dispatch: None,
            invocation: None,
            value_binding: None,
            resolution_error: None,
            input_collation: None,
        },
        |binding| {
            binding
                .into_uncontrolled()
                .expect("ordinary SQL value binding")
        },
    );
    let call = Expr::Func {
        order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
        binding: Some(binding),
        name: name.into(),
        args: Vec::new(),
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    };
    let precision = u32::try_from(svf.typmod)
        .ok()
        .map(|precision| precision.min(6));
    let target = precision.and_then(|precision| {
        use crate::ast::ColumnType;
        Some(match name {
            "current_time" => ColumnType::TimeTzPrecision(precision),
            "current_timestamp" => ColumnType::TimestampTzPrecision(precision),
            "localtime" => ColumnType::TimePrecision(precision),
            "localtimestamp" => ColumnType::TimestampPrecision(precision),
            _ => return None,
        })
    });
    Ok(match target {
        Some(target) => Expr::Cast {
            implicit: false,
            expr: Box::new(call),
            ty: target.catalog_name(),
        },
        None => call,
    })
}

pub(in crate::compiler) fn compile_sublink(sl: &pg_query::protobuf::SubLink) -> Result<Expr> {
    use pg_query::protobuf::SubLinkType;
    let body_node = sl
        .subselect
        .as_deref()
        .ok_or_else(|| SQLError::Internal("SubLink without subselect".into()))?;
    let inner_select = match body_node.node.as_ref() {
        Some(NodeEnum::SelectStmt(s)) => compile_select(s)?,
        _ => {
            return Err(SQLError::Unsupported("SubLink body must be SELECT".into()));
        }
    };
    let body = Box::new(inner_select);
    let operator = if sl.oper_name.is_empty() {
        None
    } else {
        Some(extract_strings(&sl.oper_name)?.join(""))
    };
    match sl.sub_link_type() {
        SubLinkType::ExprSublink => {
            if sl.testexpr.is_some() || operator.is_some() {
                return Err(SQLError::Internal(
                    "scalar SubLink unexpectedly has a test expression or operator".into(),
                ));
            }
            Ok(Expr::ScalarSubquery(body))
        }
        SubLinkType::ExistsSublink => {
            if sl.testexpr.is_some() || operator.is_some() {
                return Err(SQLError::Internal(
                    "EXISTS SubLink unexpectedly has a test expression or operator".into(),
                ));
            }
            Ok(Expr::Exists {
                body,
                negated: false,
            })
        }
        SubLinkType::AnySublink => {
            if !matches!(operator.as_deref(), None | Some("=")) {
                return Err(SQLError::Unsupported(format!(
                    "ANY subquery operator `{}` is not represented by InSubquery",
                    operator.as_deref().unwrap_or("")
                )));
            }
            let testexpr = sl
                .testexpr
                .as_deref()
                .ok_or_else(|| SQLError::Internal("ANY SubLink without testexpr".into()))?;
            Ok(Expr::InSubquery {
                expr: Box::new(compile_expr(testexpr)?),
                body,
                negated: false,
            })
        }
        SubLinkType::AllSublink => {
            if operator.as_deref() != Some("<>") {
                return Err(SQLError::Unsupported(format!(
                    "ALL subquery operator `{}` is not represented by InSubquery",
                    operator.as_deref().unwrap_or("")
                )));
            }
            // `lhs <> ALL (subquery)` is SQL's `lhs NOT IN (subquery)`.
            let testexpr = sl
                .testexpr
                .as_deref()
                .ok_or_else(|| SQLError::Internal("ALL SubLink without testexpr".into()))?;
            Ok(Expr::InSubquery {
                expr: Box::new(compile_expr(testexpr)?),
                body,
                negated: true,
            })
        }
        other => Err(SQLError::Unsupported(format!("SubLink type {other:?}"))),
    }
}

pub(in crate::compiler) fn compile_case_expr(c: &pg_query::protobuf::CaseExpr) -> Result<Expr> {
    let base = c
        .arg
        .as_ref()
        .map(|n| compile_expr(n))
        .transpose()?
        .map(Box::new);
    let mut when: Vec<(Expr, Expr)> = Vec::with_capacity(c.args.len());
    if c.args.is_empty() {
        return Err(SQLError::Internal(
            "CASE expression without WHEN arms".into(),
        ));
    }
    for arm in &c.args {
        let inner = arm
            .node
            .as_ref()
            .ok_or_else(|| SQLError::Internal("CASE arm without body".into()))?;
        let NodeEnum::CaseWhen(cw) = inner else {
            return Err(SQLError::Internal(format!(
                "CASE arm expected CaseWhen, got {inner:?}"
            )));
        };
        let cond = cw
            .expr
            .as_ref()
            .ok_or_else(|| SQLError::Internal("CASE WHEN without cond".into()))?;
        let result = cw
            .result
            .as_ref()
            .ok_or_else(|| SQLError::Internal("CASE WHEN without THEN".into()))?;
        when.push((compile_expr(cond)?, compile_expr(result)?));
    }
    let else_branch = c
        .defresult
        .as_ref()
        .map(|n| compile_expr(n))
        .transpose()?
        .map(Box::new);
    Ok(Expr::Case {
        base,
        when,
        else_branch,
    })
}
