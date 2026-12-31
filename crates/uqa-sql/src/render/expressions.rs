//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar SQL reconstruction with query-local window identities.

use super::window::window_sql;
use super::{expr_list_in, ident, order_by_sql_in, select_sql, value_sql};
use crate::ast::{Expr, OrderBy, WindowDefinition};
use crate::SQLError;
use std::fmt::Write as _;

pub(super) fn render_expr(expression: &Expr) -> Result<String, SQLError> {
    render_expr_in(expression, &[])
}

#[expect(
    clippy::too_many_lines,
    reason = "exhaustive scalar rendering keeps every durable AST variant explicit"
)]
pub(super) fn render_expr_in(
    expression: &Expr,
    windows: &[WindowDefinition],
) -> Result<String, SQLError> {
    let render_expr = |expression| render_expr_in(expression, windows);
    let expr_list = |expressions: &[Expr]| expr_list_in(expressions, windows);
    let order_by_sql = |orders: &[OrderBy]| order_by_sql_in(orders, windows);
    if let Some(clause) = crate::catalog::collations::expression::ast_clause(expression)? {
        return Ok(format!(
            "({} COLLATE {})",
            render_expr(clause.argument)?,
            clause.executable_name()?
        ));
    }
    if let Expr::Func {
        binding: Some(binding),
        args,
        ..
    } = expression
    {
        if let Some(crate::ast::FunctionDispatch::Pattern { operator, .. }) = binding.dispatch {
            return super::pattern_sql(operator, args, render_expr);
        }
        let symbol = match binding.dispatch {
            Some(crate::ast::FunctionDispatch::CatalogBinary) => Some(binding.name.as_ref()),
            Some(
                crate::ast::FunctionDispatch::Range { operation, .. }
                | crate::ast::FunctionDispatch::DeclaredRange { operation, .. },
            ) if !binding.is_range_predicate_call() => operation.operator_symbol(),
            Some(dispatch) if dispatch.is_concatenation() => {
                Some(crate::type_resolution::concatenation::SYMBOL)
            }
            _ => None,
        };
        if let Some(symbol) = symbol {
            let [left, right] = args.as_slice() else {
                return Err(SQLError::Internal(
                    "invalid binary operator operands".into(),
                ));
            };
            return Ok(format!(
                "({} {symbol} {})",
                render_expr(left)?,
                render_expr(right)?
            ));
        }
    }
    Ok(match expression {
        Expr::Star => "*".into(),
        Expr::QualifiedStar(qualifier) => format!("{}.*", ident(qualifier)),
        Expr::Default => "DEFAULT".into(),
        Expr::Column(name) => ident(name),
        Expr::QualifiedColumn { qualifier, column } => {
            format!("{}.{}", ident(qualifier), ident(column))
        }
        Expr::Position(position) => {
            return Err(SQLError::Internal(format!(
                "input column {position} requires its range for SQL rendering"
            )))
        }
        Expr::InternalColumn(column) => {
            return Err(SQLError::Internal(format!(
                "executor-only column {column:?} reached durable SQL rendering"
            )))
        }
        Expr::Literal(value) => value_sql(value)?,
        Expr::TypedLiteral { value, ty, .. } => format!("({})::{ty}", value_sql(value)?),
        Expr::RetainedLiteral(literal) => render_expr(&literal.materialize()?)?,
        Expr::Param(index) => format!("${index}"),
        Expr::Func {
            binding:
                Some(crate::ast::FunctionBinding {
                    dispatch: Some(dispatch @ crate::ast::FunctionDispatch::JSONExtract { .. }),
                    ..
                }),
            args,
            ..
        } => {
            let [lhs, rhs] = args.as_slice() else {
                return Err(SQLError::Internal(
                    "JSON extraction requires two operands".into(),
                ));
            };
            let operator = dispatch.json_extraction_symbol().expect("JSON operator");
            format!("({} {operator} {})", render_expr(lhs)?, render_expr(rhs)?)
        }
        Expr::Func {
            binding: Some(binding),
            args,
            ..
        } if binding.has_packed_json_path() => {
            let [input, path] = args.as_slice() else {
                return Err(SQLError::Internal(
                    "JSON path call requires two arguments".into(),
                ));
            };
            format!(
                "{}({}, VARIADIC {})",
                binding.name,
                render_expr(input)?,
                render_expr(path)?
            )
        }
        Expr::Func {
            name,
            binding,
            args,
            distinct,
            order_by,
            order_syntax,
            filter,
            ..
        } => {
            if let Some(crate::ast::FunctionDispatch::XMLParse {
                document,
                preserve_whitespace,
            }) = binding.as_ref().and_then(|b| b.dispatch)
            {
                return crate::xml::parse_expression_sql(
                    args,
                    document,
                    preserve_whitespace,
                    render_expr,
                );
            }
            let spelling = order_syntax.rendering(binding.as_ref());
            if spelling.is_sql_syntax() {
                return crate::render::standard_function_sql(
                    spelling,
                    args,
                    render_expr,
                    crate::render::function_syntax::syntax_literal,
                    true,
                );
            }
            if let Some(crate::ast::FunctionDispatch::NumericOperator(operator)) =
                binding.as_ref().and_then(|binding| binding.dispatch)
            {
                return match args.as_slice() {
                    [argument] if operator.arity() == 1 => Ok(format!(
                        "({} {})",
                        operator.symbol(),
                        render_expr(argument)?
                    )),
                    [left, right] if operator.arity() == 2 => Ok(format!(
                        "({} {} {})",
                        render_expr(left)?,
                        operator.symbol(),
                        render_expr(right)?
                    )),
                    _ => Err(SQLError::Internal(
                        "invalid numeric operator operands".into(),
                    )),
                };
            }
            let arguments = expr_list(args)?;
            let within_group = *order_syntax == crate::ast::FunctionOrderSyntax::WithinGroup;
            let order = (within_group || !order_by.is_empty())
                .then(|| order_by_sql(order_by))
                .transpose()?;
            super::function_syntax::call_sql(
                super::function_syntax::ordinary_function_name(name, binding.as_ref()).as_ref(),
                arguments,
                *distinct,
                order.as_deref(),
                within_group,
                filter.as_deref().map(render_expr).transpose()?.as_deref(),
            )
        }
        Expr::Array(items) => format!("ARRAY[{}]", expr_list(items)?),
        Expr::CompositeRow { items, binding } => {
            format!("ROW({})::{}", expr_list(items)?, binding.ty)
        }
        Expr::Row(items) => format!("ROW({})", expr_list(items)?),
        Expr::Binary { op, lhs, rhs } => {
            format!("({} {} {})", render_expr(lhs)?, op.sql(), render_expr(rhs)?)
        }
        Expr::UnaryMinus(inner) => format!("(-{})", render_expr(inner)?),
        Expr::Not(inner) => format!("(NOT {})", render_expr(inner)?),
        Expr::And(items) => format!(
            "({})",
            items
                .iter()
                .map(render_expr)
                .collect::<Result<Vec<_>, _>>()?
                .join(" AND ")
        ),
        Expr::Or(items) => format!(
            "({})",
            items
                .iter()
                .map(render_expr)
                .collect::<Result<Vec<_>, _>>()?
                .join(" OR ")
        ),
        Expr::IsNull { expr, negated } => format!(
            "({} IS {}NULL)",
            render_expr(expr)?,
            if *negated { "NOT " } else { "" }
        ),
        Expr::Between { expr, low, high } => format!(
            "({} BETWEEN {} AND {})",
            render_expr(expr)?,
            render_expr(low)?,
            render_expr(high)?
        ),
        Expr::InList {
            expr,
            list,
            negated,
        } => format!(
            "({} {}IN ({}))",
            render_expr(expr)?,
            if *negated { "NOT " } else { "" },
            expr_list(list)?
        ),
        Expr::WindowCall {
            name,
            args,
            spec,
            filter,
            ..
        } => format!(
            "{name}({}){} OVER {}",
            expr_list(args)?,
            filter
                .as_deref()
                .map(render_expr)
                .transpose()?
                .map_or_else(String::new, |filter| format!(" FILTER (WHERE {filter})")),
            window_sql(spec, windows)?
        ),
        Expr::Case {
            base,
            when,
            else_branch,
        } => {
            let mut rendered = String::from("CASE");
            if let Some(base) = base {
                rendered.push(' ');
                rendered.push_str(&render_expr(base)?);
            }
            for (condition, result) in when {
                write!(
                    &mut rendered,
                    " WHEN {} THEN {}",
                    render_expr(condition)?,
                    render_expr(result)?
                )
                .expect("writing to a String cannot fail");
            }
            if let Some(branch) = else_branch {
                rendered.push_str(" ELSE ");
                rendered.push_str(&render_expr(branch)?);
            }
            rendered.push_str(" END");
            rendered
        }
        Expr::Cast { expr, ty, .. } => format!("CAST({} AS {ty})", render_expr(expr)?),
        Expr::ScalarSubquery(body) => format!("({})", select_sql(body)?),
        Expr::ArraySubquery(body) => format!("ARRAY({})", select_sql(body)?),
        Expr::QuantifiedSubquery {
            expr,
            body,
            operator,
            quantifier,
            ..
        } => format!(
            "({} {} ({}))",
            render_expr(expr)?,
            quantifier.qualified_subquery_operator_sql(operator)?,
            select_sql(body)?
        ),
        Expr::Exists { body, negated } => format!(
            "{}EXISTS ({})",
            if *negated { "NOT " } else { "" },
            select_sql(body)?
        ),
        Expr::InSubquery {
            expr,
            body,
            negated,
        } => format!(
            "({} {}IN ({}))",
            render_expr(expr)?,
            if *negated { "NOT " } else { "" },
            select_sql(body)?
        ),
    })
}
