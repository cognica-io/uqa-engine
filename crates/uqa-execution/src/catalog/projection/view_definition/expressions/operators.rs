//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{numeric_operator_precedence, Deparser, QueryPlan, SQLError, ScalarExpr, Scope};
use uqa_core::Value;

impl Deparser<'_> {
    pub(super) fn selected_operator(
        &self,
        binding: Option<&uqa_sql::ast::FunctionBinding>,
        args: &[ScalarExpr],
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<Option<String>, SQLError> {
        use crate::catalog::namespaces;
        use uqa_sql::ast::FunctionDispatch;
        let Some(binding) = binding else {
            return Ok(None);
        };
        if matches!(
            binding.dispatch,
            Some(
                FunctionDispatch::IsDistinct
                    | FunctionDispatch::ValueIsDistinct
                    | FunctionDispatch::Conditional(_)
            )
        ) {
            return Ok(None);
        }
        let oid = binding.operator_oid().or_else(|| match binding.dispatch {
            Some(FunctionDispatch::Pattern { oid, .. }) => oid,
            Some(FunctionDispatch::Concat { oid }) => oid.and_then(std::num::NonZeroU32::new),
            _ => None,
        });
        let Some(oid) = oid else { return Ok(None) };
        let row = self
            .catalog
            .operator_by_oid(oid.get())
            .ok_or_else(|| SQLError::Internal(format!("missing operator {oid}")))?;
        let path = namespaces::current_schema_names(
            self.catalog,
            &self.dynamic,
            &self.dynamic.current_user,
            true,
        );
        let qualified;
        let token = if self.catalog.operator_visible(row, &path) {
            // Native syntax keeps its ordinary precedence when no qualification is necessary.
            if matches!(
                binding.dispatch,
                Some(
                    FunctionDispatch::NumericOperator(_)
                        | FunctionDispatch::Pattern { .. }
                        | FunctionDispatch::Concat { .. }
                )
            ) {
                return Ok(None);
            }
            row.name
        } else {
            let schema = u32::try_from(row.namespace)
                .ok()
                .and_then(std::num::NonZeroU32::new)
                .ok_or_else(|| SQLError::Internal("invalid operator schema".into()))?;
            let name = namespaces::schema_name(self.catalog, schema)?;
            qualified = format!(
                "OPERATOR({}.{})",
                uqa_sql::expr::quote_ident(&name),
                row.name
            );
            &qualified
        };
        if let Some(dispatch @ (FunctionDispatch::AnyOperator | FunctionDispatch::AllOperator)) =
            binding.dispatch
        {
            return self
                .quantified_operator(dispatch, args, Some(token), scope, subqueries)
                .map(Some);
        }
        let operand = |input| self.operand(input, 80, false, scope, subqueries);
        Ok(Some(self.parenthesize(match args {
            [right] => format!("{token} {}", operand(right)?),
            [left, right] => format!("{} {token} {}", operand(left)?, operand(right)?),
            _ => return Err(SQLError::Internal("invalid operator operands".into())),
        })))
    }

    pub(super) fn quantified_operator(
        &self,
        dispatch: uqa_sql::ast::FunctionDispatch,
        args: &[ScalarExpr],
        selected: Option<&str>,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        use uqa_sql::ast::FunctionDispatch;
        let [left, right, ScalarExpr::Literal(Value::Str(operator))] = args else {
            return Err(SQLError::Internal(
                "invalid quantified operator operands".into(),
            ));
        };
        let operator = selected.unwrap_or(operator);
        // The array stands inside the parentheses `ANY` and `ALL` write, so it needs none of its own.
        Ok(self.parenthesize(format!(
            "{} {operator} {} ({})",
            self.operand(left, 80, false, scope, subqueries)?,
            if dispatch == FunctionDispatch::AnyOperator {
                "ANY"
            } else {
                "ALL"
            },
            self.expression(right, scope, subqueries)?
        )))
    }

    pub(super) fn distinct_operator(
        &self,
        args: &[ScalarExpr],
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let [left, right] = args else {
            return Err(SQLError::Internal("invalid distinct operands".into()));
        };
        Ok(self.parenthesize(format!(
            "{} IS DISTINCT FROM {}",
            self.operand(left, 80, false, scope, subqueries)?,
            self.operand(right, 80, false, scope, subqueries)?
        )))
    }

    pub(super) fn json_path_call(
        &self,
        name: &str,
        args: &[ScalarExpr],
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let [input, path] = args else {
            return Err(SQLError::Internal(
                "JSON path call requires two arguments".into(),
            ));
        };
        Ok(format!(
            "{name}({}, VARIADIC {})",
            self.expression(input, scope, subqueries)?,
            self.expression(path, scope, subqueries)?
        ))
    }

    pub(super) fn numeric_operator(
        &self,
        operator: uqa_sql::ast::NumericOperator,
        args: &[ScalarExpr],
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let priority = numeric_operator_precedence(operator);
        let arithmetic = priority != 0;
        // Generic numeric operators keep nested operator expressions parenthesized;
        // casts and self-delimiting expressions retain their existing syntax.
        let priority = if arithmetic { priority } else { 80 };
        let separator = |operand: &str| if operand.starts_with('\n') { "" } else { " " };
        let text = match args {
            [argument] if operator.arity() == 1 => {
                let argument = self.operand(argument, priority, false, scope, subqueries)?;
                format!("{}{}{argument}", operator.symbol(), separator(&argument))
            }
            [left, right] if operator.arity() == 2 => {
                let left = self.operand(left, priority, false, scope, subqueries)?;
                let right = self.operand(right, priority, arithmetic, scope, subqueries)?;
                format!("{left} {}{}{right}", operator.symbol(), separator(&right))
            }
            _ => {
                return Err(SQLError::Internal(
                    "invalid numeric operator operands".into(),
                ))
            }
        };
        Ok(self.parenthesize(text))
    }

    pub(super) fn json_operator(
        &self,
        symbol: &str,
        args: &[ScalarExpr],
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let [left, right] = args else {
            return Err(SQLError::Internal(
                "JSON extraction requires two operands".into(),
            ));
        };
        Ok(self.parenthesize(format!(
            "{} {symbol} {}",
            self.operand(left, 80, false, scope, subqueries)?,
            self.operand(right, 80, false, scope, subqueries)?,
        )))
    }
}
