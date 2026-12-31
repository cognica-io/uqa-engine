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

fn collated_operand(operand: Expr, parts: &[Node]) -> Result<Expr> {
    let name = compile_collation_name(parts)?;
    Ok(dispatched_call(
        FunctionDispatch::Collate { oid: None },
        vec![operand, Expr::Literal(Value::Str(name))],
    ))
}

pub(in crate::compiler) fn compile_collation_name(parts: &[Node]) -> Result<String> {
    Ok(crate::catalog::collations::expression::qualified_identifier(&extract_strings(parts)?))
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

pub(super) fn dispatched_call(dispatch: FunctionDispatch, args: Vec<Expr>) -> Expr {
    Expr::dispatched_call(dispatch, args)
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
            collated_operand(compile_expr(argument)?, &clause.collname)
        }
        NodeEnum::AExpr(a) => compile_a_expr(a),
        NodeEnum::SqlvalueFunction(svf) => compile_sql_value_function(svf),
        NodeEnum::MergeSupportFunc(_) => {
            Ok(dispatched_call(FunctionDispatch::MergeAction, Vec::new()))
        }
        NodeEnum::XmlExpr(x) if x.op() == pg_query::protobuf::XmlExprOp::IsXmlparse => {
            compile_xml_parse(x)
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
                .map(compile_list_item)
                .collect::<Result<Vec<_>>>()?;
            Ok(Expr::Row(elements))
        }
        NodeEnum::AIndirection(ind) => compile_indirection(ind, false),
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

/// Only an entire target or list element can contribute multiple fields.
pub(in crate::compiler) fn compile_list_item(node: &Node) -> Result<Expr> {
    if let Some(NodeEnum::AIndirection(ind)) = node.node.as_ref() {
        compile_indirection(ind, true)
    } else {
        compile_expr(node)
    }
}

fn compile_indirection(ind: &pg_query::protobuf::AIndirection, list_item: bool) -> Result<Expr> {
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
                current = compile_indices(current, indices)?;
                continue;
            }
            NodeEnum::AStar(_) => {
                if !list_item || position + 1 != ind.indirection.len() {
                    return Err(SQLError::Unsupported(
                        "row expansion via \"*\" is not supported here".into(),
                    ));
                }
                current = dispatched_call(FunctionDispatch::FieldSelect, vec![current, Expr::Star]);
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

/// `expr[i]`, `expr[lo:hi]`, and chains thereof. The complete array-indirection group is lowered as one operation because `PostgreSQL` resolves all dimensions together and treats every dimension as a slice when any dimension contains a colon.
fn compile_indices(current: Expr, indices: &[Node]) -> Result<Expr> {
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
                    .ok_or_else(|| SQLError::Internal("subscript without index".into()))?,
            );
        }
    }
    Ok(dispatched_call(
        if has_slice {
            FunctionDispatch::ArraySlicesWithBounds(omitted)
        } else {
            FunctionDispatch::ArraySubscripts
        },
        args,
    ))
}

pub(in crate::compiler) fn compile_sql_value_function(
    svf: &pg_query::protobuf::SqlValueFunction,
) -> Result<Expr> {
    let value = crate::ast::SQLValueExpression::from_parser(svf.op(), svf.typmod)
        .ok_or_else(|| SQLError::Unsupported(format!("SQL value function {:?}", svf.op())))?;
    let name = value.implementation();
    // SQL value syntax cannot select a user overload, but fixed built-ins must retain the registry's canonical identity.
    let mut binding = crate::type_resolution::resolve_fixed_syntax_binding_with_control(
        name,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    .map_or_else(
        || FunctionBinding {
            object_id: None,
            builtin_oid: None,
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
    binding.value_binding = Some(Box::new(crate::ast::FunctionValueBinding::SQLValue(value)));
    Ok(Expr::Func {
        order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
        binding: Some(binding),
        name: name.into(),
        args: Vec::new(),
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    })
}

pub(in crate::compiler) fn compile_sublink(sl: &pg_query::protobuf::SubLink) -> Result<Expr> {
    finish_sublink(sl, compile_select(sublink_query(sl)?)?)
}

pub(super) fn sublink_query(
    sl: &pg_query::protobuf::SubLink,
) -> Result<&pg_query::protobuf::SelectStmt> {
    let node = sl
        .subselect
        .as_deref()
        .ok_or_else(|| SQLError::Internal("SubLink without subselect".into()))?;
    match node.node.as_ref() {
        Some(NodeEnum::SelectStmt(stmt)) => Ok(stmt),
        _ => Err(SQLError::Unsupported("SubLink body must be SELECT".into())),
    }
}

pub(super) fn finish_sublink(
    sl: &pg_query::protobuf::SubLink,
    inner_select: crate::ast::SelectStmt,
) -> Result<Expr> {
    use pg_query::protobuf::SubLinkType;
    let body = Box::new(inner_select);
    let operator = extract_strings(&sl.oper_name)?;
    match sl.sub_link_type() {
        kind @ (SubLinkType::ExprSublink | SubLinkType::ArraySublink) => {
            if sl.testexpr.is_some() || !operator.is_empty() {
                return Err(SQLError::Internal(
                    "scalar SubLink unexpectedly has a test expression or operator".into(),
                ));
            }
            Ok(if kind == SubLinkType::ArraySublink {
                Expr::ArraySubquery(body)
            } else {
                Expr::ScalarSubquery(body)
            })
        }
        SubLinkType::ExistsSublink => {
            if sl.testexpr.is_some() || !operator.is_empty() {
                return Err(SQLError::Internal(
                    "EXISTS SubLink unexpectedly has a test expression or operator".into(),
                ));
            }
            Ok(Expr::Exists {
                body,
                negated: false,
            })
        }
        kind @ (SubLinkType::AnySublink | SubLinkType::AllSublink) => {
            use crate::ast::{BinaryOp, Quantifier};
            let quantifier = if kind == SubLinkType::AnySublink {
                Quantifier::Any
            } else {
                Quantifier::All
            };
            let test = sl.testexpr.as_deref().ok_or_else(|| {
                SQLError::Internal(format!("{} SubLink without testexpr", quantifier.sql()))
            })?;
            let expr = Box::new(compile_expr(test)?);
            let membership = match (quantifier, operator.as_slice()) {
                (Quantifier::Any, []) => Some(false),
                (Quantifier::Any, [symbol]) if symbol == BinaryOp::Equal.sql() => Some(false),
                (Quantifier::All, [symbol]) if symbol == BinaryOp::NotEqual.sql() => Some(true),
                _ => None,
            };
            if let Some(negated) = membership {
                Ok(Expr::InSubquery {
                    expr,
                    body,
                    negated,
                })
            } else {
                Ok(Expr::QuantifiedSubquery {
                    test: None,
                    expr,
                    body,
                    operator,
                    quantifier,
                })
            }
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

fn compile_xml_parse(x: &pg_query::protobuf::XmlExpr) -> Result<Expr> {
    use pg_query::protobuf::XmlOptionType;
    let [text, preserve] = x.args.as_slice() else {
        return Err(SQLError::Internal(
            "missing XMLPARSE input or whitespace option".into(),
        ));
    };
    let Expr::Literal(Value::Bool(preserve_whitespace), ..) = compile_expr(preserve)? else {
        return Err(SQLError::Internal(
            "invalid XMLPARSE whitespace option".into(),
        ));
    };
    let document = match x.xmloption() {
        XmlOptionType::XmloptionDocument => true,
        XmlOptionType::XmloptionContent => false,
        _ => return Err(SQLError::Internal("invalid XMLPARSE document mode".into())),
    };
    Ok(dispatched_call(
        FunctionDispatch::XMLParse {
            document,
            preserve_whitespace,
        },
        vec![compile_expr(text)?],
    ))
}
