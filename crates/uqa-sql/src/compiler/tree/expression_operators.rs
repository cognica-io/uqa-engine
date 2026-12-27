//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL operator, boolean, and null-test lowering.

use super::expression_core::{builtin_syntax_call, dispatched_call};
use super::{compile_expr, extract_strings, BinaryOp, Expr, NodeEnum, Result, SQLError, Value};
use crate::ast::{FunctionBinding, FunctionDispatch, NumericOperator, PatternOperator};

fn compile_pattern_operand(
    rhs: &pg_query::protobuf::Node,
    wrapper_name: &str,
    operator_name: &str,
    operator_location: i32,
) -> Result<Expr> {
    let Some(NodeEnum::FuncCall(function)) = rhs.node.as_ref() else {
        return compile_expr(rhs);
    };
    let function_name = extract_strings(&function.funcname)?;
    if function.location != operator_location
        || !matches!(function_name.as_slice(), [schema, local] if schema == crate::catalog::VirtualRelation::PgProc.namespace() && local == wrapper_name)
    {
        return compile_expr(rhs);
    }
    if function.agg_distinct
        || function.agg_star
        || function.agg_within_group
        || function.func_variadic
        || !function.agg_order.is_empty()
        || function.agg_filter.is_some()
        || function.over.is_some()
    {
        return Err(SQLError::Internal(format!(
            "{operator_name} wrapper contains aggregate/function modifiers"
        )));
    }
    if !matches!(function.args.len(), 1 | 2) {
        return Err(SQLError::Internal(format!(
            "{wrapper_name} expects a pattern and optional escape"
        )));
    }
    Ok(dispatched_call(
        FunctionDispatch::PatternEscape {
            similar: wrapper_name == "similar_to_escape",
        },
        function
            .args
            .iter()
            .map(compile_expr)
            .collect::<Result<Vec<_>>>()?,
    ))
}

#[expect(
    clippy::too_many_lines,
    reason = "ordered PostgreSQL lowering preserves syntax and error precedence"
)]
pub(in crate::compiler) fn compile_a_expr(a: &pg_query::protobuf::AExpr) -> Result<Expr> {
    use pg_query::protobuf::AExprKind;
    let kind = a.kind();
    match kind {
        AExprKind::AexprOp => compile_operator(a),
        AExprKind::AexprBetween
        | AExprKind::AexprNotBetween
        | AExprKind::AexprBetweenSym
        | AExprKind::AexprNotBetweenSym => compile_between(a),
        AExprKind::AexprDistinct | AExprKind::AexprNotDistinct => {
            let lhs = a
                .lexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("IS DISTINCT FROM without lhs".into()))?;
            let rhs = a
                .rexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("IS DISTINCT FROM without rhs".into()))?;
            let left = compile_expr(lhs)?;
            let right = compile_expr(rhs)?;
            if matches!(left, Expr::Literal(Value::Null))
                || matches!(right, Expr::Literal(Value::Null))
            {
                let argument = if matches!(right, Expr::Literal(Value::Null)) {
                    left
                } else {
                    right
                };
                return Ok(dispatched_call(
                    FunctionDispatch::ValueNullTest {
                        negated: matches!(kind, AExprKind::AexprDistinct),
                    },
                    vec![argument],
                ));
            }
            let call = dispatched_call(FunctionDispatch::IsDistinct, vec![left, right]);
            Ok(if matches!(kind, AExprKind::AexprNotDistinct) {
                dispatched_call(FunctionDispatch::DistinctNot, vec![call])
            } else {
                call
            })
        }
        AExprKind::AexprSimilar => {
            // `expr SIMILAR TO pattern` arrives with the pattern
            // wrapped in `similar_to_escape(pattern[, escape])`.
            let op_name = extract_strings(&a.name)?.join("");
            let lhs = a
                .lexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("SIMILAR TO without lhs".into()))?;
            let rhs = a
                .rexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("SIMILAR TO without rhs".into()))?;
            let args = vec![
                compile_expr(lhs)?,
                compile_pattern_operand(rhs, "similar_to_escape", "SIMILAR TO", a.location)?,
            ];
            let operator = match op_name.as_str() {
                "~" => PatternOperator::Regex,
                "!~" => PatternOperator::NotRegex,
                other => {
                    return Err(SQLError::Internal(format!(
                        "SIMILAR TO has unexpected operator `{other}`"
                    )))
                }
            };
            Ok(dispatched_call(
                FunctionDispatch::Pattern {
                    operator,
                    oid: None,
                },
                args,
            ))
        }
        AExprKind::AexprOpAny | AExprKind::AexprOpAll => {
            let op_name = extract_strings(&a.name)?.join(".");
            let lhs = a
                .lexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("ANY/ALL without lhs".into()))?;
            let rhs = a
                .rexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("ANY/ALL without rhs".into()))?;
            let dispatch = if matches!(kind, AExprKind::AexprOpAny) {
                FunctionDispatch::AnyOperator
            } else {
                FunctionDispatch::AllOperator
            };
            Ok(dispatched_call(
                dispatch,
                vec![
                    compile_expr(lhs)?,
                    compile_expr(rhs)?,
                    Expr::Literal(Value::Str(op_name)),
                ],
            ))
        }
        AExprKind::AexprNullif => {
            let lhs = a
                .lexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("NULLIF without lhs".into()))?;
            let rhs = a
                .rexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("NULLIF without rhs".into()))?;
            return Ok(builtin_syntax_call(
                crate::ast::ConditionalExpression::NullIf,
                vec![compile_expr(lhs)?, compile_expr(rhs)?],
            ));
        }
        AExprKind::AexprLike | AExprKind::AexprIlike => {
            let op_name = extract_strings(&a.name)?.join("");
            let operator = PatternOperator::from_symbol(&op_name)
                .filter(|operator| operator.is_like())
                .ok_or_else(|| {
                    SQLError::Internal(format!("LIKE has unexpected operator `{op_name}`"))
                })?;
            let lhs = a
                .lexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("LIKE without lhs".into()))?;
            let rhs = a
                .rexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("LIKE without rhs".into()))?;
            let args = vec![
                compile_expr(lhs)?,
                compile_pattern_operand(rhs, "like_escape", "LIKE", a.location)?,
            ];
            Ok(dispatched_call(
                FunctionDispatch::Pattern {
                    operator,
                    oid: None,
                },
                args,
            ))
        }
        AExprKind::AexprIn => {
            let expr = a
                .lexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("IN without lhs".into()))?;
            let rhs = a
                .rexpr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("IN without rhs".into()))?;
            let items = match rhs.node.as_ref() {
                Some(NodeEnum::List(l)) => l.items.clone(),
                _ => return Err(SQLError::Internal("IN expects list".into())),
            };
            let list: Vec<Expr> = items.iter().map(compile_expr).collect::<Result<Vec<_>>>()?;
            let operator = extract_strings(&a.name)?.join("");
            let negated = match operator.as_str() {
                "=" => false,
                "<>" => true,
                other => {
                    return Err(SQLError::Internal(format!(
                        "IN has unexpected operator `{other}`"
                    )));
                }
            };
            Ok(Expr::InList {
                expr: Box::new(compile_expr(expr)?),
                list,
                negated,
            })
        }
        other => Err(SQLError::Unsupported(format!("AExpr kind: {other:?}"))),
    }
}

// Select the output node before reading children, then lower each operand once. Recursive calls retain two operand slots instead of a separate pair for every operator spelling.
#[derive(Clone, Copy)]
pub(crate) enum OperatorLowering {
    Binary(BinaryOp),
    Dispatched(FunctionDispatch),
    Call(crate::catalog::operators::ScalarOperator),
    Catalog(&'static str),
}

impl OperatorLowering {
    pub(crate) fn from_syntax(name: &str) -> Option<Self> {
        if let Some(operator) = crate::ast::ComparisonOperator::from_symbol(name) {
            return Some(Self::Binary(operator.binary()));
        }
        if let Some(operator) = crate::catalog::operators::ScalarOperator::from_symbol(name) {
            return Some(Self::Call(operator));
        }
        if let Some(operator) = PatternOperator::from_symbol(name) {
            return Some(Self::Dispatched(FunctionDispatch::Pattern {
                operator,
                oid: None,
            }));
        }
        Some(match name {
            "+" => Self::Binary(BinaryOp::Add),
            "-" => Self::Binary(BinaryOp::Subtract),
            "*" => Self::Binary(BinaryOp::Multiply),
            "/" => Self::Binary(BinaryOp::Divide),
            crate::type_resolution::concatenation::SYMBOL => {
                Self::Dispatched(FunctionDispatch::Concat { oid: None })
            }
            "%" => Self::Dispatched(FunctionDispatch::NumericOperator(NumericOperator::Modulo)),
            "^" => Self::Dispatched(FunctionDispatch::NumericOperator(NumericOperator::Power)),
            "&" => Self::Dispatched(FunctionDispatch::NumericOperator(NumericOperator::BitAnd)),
            "|" => Self::Dispatched(FunctionDispatch::NumericOperator(NumericOperator::BitOr)),
            "#" => Self::Dispatched(FunctionDispatch::NumericOperator(NumericOperator::BitXor)),
            "<<" => Self::Dispatched(FunctionDispatch::NumericOperator(
                NumericOperator::ShiftLeft,
            )),
            ">>" => Self::Dispatched(FunctionDispatch::NumericOperator(
                NumericOperator::ShiftRight,
            )),
            "->" | "->>" => Self::Dispatched(FunctionDispatch::JSONExtract {
                as_text: name == "->>",
                path: false,
            }),
            "#>" | "#>>" => Self::Dispatched(FunctionDispatch::JSONExtract {
                as_text: name == "#>>",
                path: true,
            }),
            _ => Self::Catalog(crate::ast::RangeFunctionOperation::catalog_token(name)?),
        })
    }

    fn finish(self, lhs: Expr, rhs: Expr) -> Expr {
        let (name, binding) = match self {
            Self::Binary(op) => {
                return Expr::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                }
            }
            Self::Dispatched(dispatch) => return dispatched_call(dispatch, vec![lhs, rhs]),
            Self::Catalog(token) => return catalog_operator(token, vec![lhs, rhs]),
            Self::Call(operator) if operator.uses_catalog_procedure() => {
                return catalog_operator(operator.symbol(), vec![lhs, rhs]);
            }
            Self::Call(operator) => {
                let label = operator.label();
                let mut binding = FunctionBinding::builtin_with_oid(label, None, None);
                binding.value_binding = Some(Box::new(
                    crate::ast::FunctionValueBinding::OperatorSyntax(operator),
                ));
                (label, Some(binding))
            }
        };
        Expr::Func {
            order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
            name: name.into(),
            binding,
            args: vec![lhs, rhs],
            distinct: false,
            order_by: Vec::new(),
            filter: None,
        }
    }
}

fn compile_operator(a: &pg_query::protobuf::AExpr) -> Result<Expr> {
    let names = extract_strings(&a.name)?;
    let op_name = names.join(".");
    let qualified = match names.as_slice() {
        [schema, token] if schema == crate::catalog::PG_CATALOG_SCHEMA => Some(token.as_str()),
        _ => None,
    };
    if a.lexpr.is_none() {
        let rhs = a
            .rexpr
            .as_ref()
            .ok_or_else(|| SQLError::Internal("AExpr missing rhs".into()))?;
        if let Some(crate::catalog::operators::Kernel::Numeric(operator)) =
            qualified.and_then(crate::catalog::operators::Kernel::prefix)
        {
            return Ok(qualified_dispatch(
                FunctionDispatch::NumericOperator(operator),
                vec![compile_expr(rhs)?],
            ));
        }
        return compile_unary_operator(&op_name, rhs);
    }
    let lhs = a
        .lexpr
        .as_ref()
        .ok_or_else(|| SQLError::Internal("AExpr missing lhs".into()))?;
    let rhs = a
        .rexpr
        .as_ref()
        .ok_or_else(|| SQLError::Internal("AExpr missing rhs".into()))?;
    let left = compile_expr(lhs)?;
    let right = compile_expr(rhs)?;
    match qualified.and_then(OperatorLowering::from_syntax) {
        Some(OperatorLowering::Dispatched(dispatch)) => {
            return Ok(qualified_dispatch(dispatch, vec![left, right]));
        }
        Some(OperatorLowering::Catalog(token)) => {
            return Ok(qualified_operator(catalog_operator(
                token,
                vec![left, right],
            )));
        }
        _ => {}
    }
    Ok(
        if let Some(target) = OperatorLowering::from_syntax(&op_name) {
            target.finish(left, right)
        } else {
            catalog_operator(&op_name, vec![left, right])
        },
    )
}

fn qualified_dispatch(dispatch: FunctionDispatch, args: Vec<Expr>) -> Expr {
    qualified_operator(dispatched_call(dispatch, args))
}

fn qualified_operator(mut expression: Expr) -> Expr {
    let Expr::Func {
        binding: Some(binding),
        ..
    } = &mut expression
    else {
        unreachable!("operator call")
    };
    binding.value_binding = Some(Box::new(
        crate::ast::FunctionValueBinding::OperatorNamespace(
            FunctionBinding::bootstrap_operator_namespace(),
        ),
    ));
    expression
}

fn catalog_operator(name: &str, args: Vec<Expr>) -> Expr {
    let mut binding = FunctionBinding::dispatched(FunctionDispatch::CatalogBinary);
    binding.name = name.into();
    Expr::Func {
        order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
        name: name.into(),
        binding: Some(binding),
        args,
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    }
}

fn compile_unary_operator(name: &str, rhs: &pg_query::protobuf::Node) -> Result<Expr> {
    let rhs = compile_expr(rhs)?;
    use crate::catalog::operators::Kernel;
    Ok(match Kernel::prefix(name) {
        Some(Kernel::Numeric(operator)) => {
            dispatched_call(FunctionDispatch::NumericOperator(operator), vec![rhs])
        }
        Some(Kernel::Negate) => Expr::UnaryMinus(Box::new(rhs)),
        Some(
            Kernel::Binary(_)
            | Kernel::JSONExists(_)
            | Kernel::JSONPath(_)
            | Kernel::Network(_)
            | Kernel::TextSearch,
        ) => {
            unreachable!("prefix operator")
        }
        None => catalog_operator(name, vec![rhs]),
    })
}

pub(in crate::compiler) fn compile_bool_expr(b: &pg_query::protobuf::BoolExpr) -> Result<Expr> {
    use pg_query::protobuf::BoolExprType;
    let kind = b.boolop();
    let args: Vec<Expr> = b
        .args
        .iter()
        .map(compile_expr)
        .collect::<Result<Vec<_>>>()?;
    match kind {
        BoolExprType::AndExpr if args.len() >= 2 => Ok(Expr::And(args)),
        BoolExprType::OrExpr if args.len() >= 2 => Ok(Expr::Or(args)),
        BoolExprType::AndExpr | BoolExprType::OrExpr => Err(SQLError::Internal(format!(
            "{kind:?} requires at least two operands, got {}",
            args.len()
        ))),
        BoolExprType::NotExpr => {
            let [arg] = args.as_slice() else {
                return Err(SQLError::Internal(format!(
                    "NOT requires exactly one operand, got {}",
                    args.len()
                )));
            };
            Ok(Expr::Not(Box::new(arg.clone())))
        }
        _ => Err(SQLError::Unsupported(format!("BoolExpr {kind:?}"))),
    }
}

pub(in crate::compiler) fn compile_null_test(n: &pg_query::protobuf::NullTest) -> Result<Expr> {
    use pg_query::protobuf::NullTestType;
    let arg = n
        .arg
        .as_ref()
        .ok_or_else(|| SQLError::Internal("NullTest without arg".into()))?;
    let negated = match n.nulltesttype() {
        NullTestType::IsNull => false,
        NullTestType::IsNotNull => true,
        other => {
            return Err(SQLError::Internal(format!(
                "NullTest has invalid kind {other:?}"
            )));
        }
    };
    Ok(Expr::IsNull {
        expr: Box::new(compile_expr(arg)?),
        negated,
    })
}

/// Expand before binding so each comparison owns its coercions, subqueries and runtime state, as `PostgreSQL`'s `transformAExprBetween` does.
fn compile_between(a: &pg_query::protobuf::AExpr) -> Result<Expr> {
    use pg_query::protobuf::AExprKind;
    let value = a
        .lexpr
        .as_ref()
        .ok_or_else(|| SQLError::Internal("BETWEEN without lhs".into()))?;
    let rhs = a
        .rexpr
        .as_ref()
        .ok_or_else(|| SQLError::Internal("BETWEEN without rhs".into()))?;
    let Some(NodeEnum::List(bounds)) = rhs.node.as_ref() else {
        return Err(SQLError::Internal("BETWEEN expects 2 bounds".into()));
    };
    let [low, high] = bounds.items.as_slice() else {
        return Err(SQLError::Internal("BETWEEN expects 2 bounds".into()));
    };
    let negated = matches!(
        a.kind(),
        AExprKind::AexprNotBetween | AExprKind::AexprNotBetweenSym
    );
    crate::type_resolution::between::expand(
        matches!(
            a.kind(),
            AExprKind::AexprBetweenSym | AExprKind::AexprNotBetweenSym
        ),
        negated,
        |op, upper| {
            Ok(Expr::Binary {
                op,
                lhs: Box::new(compile_expr(value)?),
                rhs: Box::new(compile_expr(if upper { high } else { low })?),
            })
        },
        |and, items| {
            if and {
                Expr::And(items)
            } else {
                Expr::Or(items)
            }
        },
    )
}
