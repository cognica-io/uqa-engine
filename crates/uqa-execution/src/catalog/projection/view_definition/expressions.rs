//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar SQL reconstruction with `PostgreSQL` operator precedence.

use std::fmt::Write as _;

use uqa_core::Value;
use uqa_sql::ast::{BinaryOp, ColumnType, Expr, FunctionBinding, FunctionDispatch};
use uqa_sql::catalog::operators::OperatorGrouping;
use uqa_sql::ir::ScalarExpr;
use uqa_sql::plan::QueryPlan;

use super::{quote_ident, render_column, Deparser, SQLError, Scope};

mod operators;
#[cfg(test)]
mod tests;

impl Deparser<'_> {
    pub fn expression(
        &self,
        expression: &ScalarExpr,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        if let Some(clause) = uqa_sql::catalog::collations::expression::scalar_clause(expression)? {
            return self.collation(clause, scope, subqueries);
        }
        match expression {
            ScalarExpr::RetainedLiteral(value) => {
                self.expression(&value.materialize()?, scope, subqueries)
            }
            ScalarExpr::Column(name) => Ok(self.column_reference(None, name, scope)),
            ScalarExpr::QualifiedColumn { qualifier, column } => {
                Ok(self.column_reference(Some(qualifier), column, scope))
            }
            ScalarExpr::Position(index) => scope
                .columns
                .get(*index)
                .map(|column| render_column(column, scope.qualify))
                .ok_or_else(|| {
                    SQLError::Internal("view column position outside source schema".into())
                }),
            ScalarExpr::Star => Ok("*".into()),
            ScalarExpr::QualifiedStar(qualifier) => Ok(format!("{}.*", quote_ident(qualifier))),
            ScalarExpr::Default => Ok("DEFAULT".into()),
            ScalarExpr::InternalColumn(_) => Err(SQLError::Internal(
                "executor-only column reached view SQL reconstruction".into(),
            )),
            ScalarExpr::Literal(value @ Value::BitString(_)) => {
                self.resolved_literal(value, &ColumnType::Bit(None))
            }
            ScalarExpr::Literal(value) => literal(value),
            ScalarExpr::TypedLiteral { value, ty, .. } => self.typed_literal(value, ty),
            ScalarExpr::Collated { expr, .. } => self.expression(expr, scope, subqueries),
            ScalarExpr::Param(index) => Ok(self.parameter(*index, scope)),
            ScalarExpr::Binary { op, lhs, rhs } => self.binary(*op, lhs, rhs, scope, subqueries),
            ScalarExpr::And(items) => self.boolean_expression(items, true, scope, subqueries),
            ScalarExpr::Or(items) => self.boolean_expression(items, false, scope, subqueries),
            ScalarExpr::Not(inner) => self.negation(inner, scope, subqueries),
            ScalarExpr::UnaryMinus(inner) => self.unary_minus(inner, scope, subqueries),
            ScalarExpr::IsNull { expr, negated } => Ok(self.parenthesize(format!(
                "{} IS {}NULL",
                self.operand(expr, Grouping::Nested, false, scope, subqueries)?,
                if *negated { "NOT " } else { "" }
            ))),
            ScalarExpr::Between { expr, low, high } => {
                let lower = self.binary(BinaryOp::GreaterEqual, expr, low, scope, subqueries)?;
                let upper = self.binary(BinaryOp::LessEqual, expr, high, scope, subqueries)?;
                Ok(self.parenthesize(format!("{lower} AND {upper}")))
            }
            ScalarExpr::InList {
                expr,
                list,
                negated,
            } => self.in_list(expr, list, *negated, scope, subqueries),
            ScalarExpr::Array(items) => Ok(format!(
                "ARRAY[{}]",
                self.expressions(items, scope, subqueries)?
            )),
            ScalarExpr::CompositeRow { items, binding, .. } => {
                self.composite_row(items, binding, scope, subqueries, true)
            }
            ScalarExpr::Row(items) => Ok(format!(
                "ROW({})",
                self.expressions(items, scope, subqueries)?
            )),
            ScalarExpr::Cast { expr, ty, implicit } => {
                self.cast_with_origin(expr, ty, *implicit, scope, subqueries)
            }
            ScalarExpr::Func { .. } => self.aggregate(expression, scope, subqueries),
            ScalarExpr::WindowCall {
                name,
                args,
                spec,
                filter,
                ..
            } => self.window_call(name, args, (filter.as_deref(), spec), scope, subqueries),
            ScalarExpr::Case {
                base,
                when,
                else_branch,
            } => self.case(
                base.as_deref(),
                when,
                else_branch.as_deref(),
                scope,
                subqueries,
            ),
            ScalarExpr::ScalarSubquery(_)
            | ScalarExpr::ArraySubquery(_)
            | ScalarExpr::Exists { .. }
            | ScalarExpr::InSubquery { .. }
            | ScalarExpr::QuantifiedSubquery { .. } => {
                self.subquery_expression(expression, scope, subqueries)
            }
        }
    }

    fn subquery_expression(
        &self,
        expression: &ScalarExpr,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        match expression {
            ScalarExpr::ArraySubquery(id) => {
                Ok(format!("ARRAY({})", self.subquery(*id, scope, subqueries)?))
            }
            ScalarExpr::ScalarSubquery(id) if *id < scope.initializers => Ok(format!(
                "({}).col1",
                uqa_sql::result::explain::InitPlan(*id)
            )),
            ScalarExpr::ScalarSubquery(id) => {
                Ok(format!("({})", self.subquery(*id, scope, subqueries)?))
            }
            ScalarExpr::Exists { subquery, negated } => Ok(format!(
                "({}EXISTS ({}))",
                if *negated { "NOT " } else { "" },
                self.subquery(*subquery, scope, subqueries)?
            )),
            ScalarExpr::InSubquery {
                expr,
                subquery,
                negated,
            } => Ok(format!(
                "({} {}IN ({}))",
                self.expression(expr, scope, subqueries)?,
                if *negated { "NOT " } else { "" },
                self.subquery(*subquery, scope, subqueries)?
            )),
            ScalarExpr::QuantifiedSubquery {
                expr,
                subquery,
                operator,
                quantifier,
                test,
            } => {
                let clause = if let Some(test) = test {
                    let name = test
                        .operators()
                        .first()
                        .and_then(|oid| uqa_sql::catalog::operators::builtin_operator(*oid))
                        .ok_or_else(|| {
                            SQLError::Internal("unknown quantified operator in view".into())
                        })?
                        .name;
                    quantifier.subquery_operator_sql(name)
                } else {
                    quantifier.qualified_subquery_operator_sql(operator)?
                };
                Ok(format!(
                    "({} {clause} ({}))",
                    self.expression(expr, scope, subqueries)?,
                    self.subquery(*subquery, scope, subqueries)?,
                ))
            }
            _ => unreachable!("selected subquery expression"),
        }
    }

    fn collation(
        &self,
        clause: uqa_sql::catalog::collations::expression::Clause<'_, ScalarExpr>,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        if let Some(schema) = self.scan_schema {
            use uqa_sql::schema::SchemaExpression;
            let arg = clause.argument.uncollated();
            if let Some(ty) = crate::order_expression_position(schema, arg)
                .and_then(|slot| schema.column_type(slot))
            {
                if clause
                    .oid
                    .is_some_and(|id| Some(id) == schema.input_collation(arg))
                {
                    return self.expression(arg, scope, subqueries);
                }
                return self.cast(arg, &ty.catalog_name(), scope, subqueries);
            }
        }
        let name = self.collation_name(&clause)?;
        Ok(self.parenthesize(format!(
            "{} COLLATE {name}",
            self.operand(clause.argument, Grouping::Nested, false, scope, subqueries)?
        )))
    }

    pub(super) fn collation_name(
        &self,
        clause: &uqa_sql::catalog::collations::expression::Clause<'_, ScalarExpr>,
    ) -> Result<String, SQLError> {
        Ok(match clause.oid {
            Some(oid) => crate::catalog::projection::regtypes::format_expression_collation(
                self.catalog,
                &self.dynamic,
                oid,
            )
            .ok_or_else(|| SQLError::Internal("unknown collation identity".into()))?,
            None => clause.name.to_string(),
        })
    }

    fn boolean_expression(
        &self,
        items: &[ScalarExpr],
        conjunction: bool,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let (operator, precedence) = if conjunction {
            (" AND ", Grouping::And)
        } else {
            (" OR ", Grouping::Or)
        };
        let expressions = items
            .iter()
            .map(|item| self.operand(item, precedence, false, scope, subqueries))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(self.parenthesize(expressions.join(operator)))
    }

    fn unary_minus(
        &self,
        inner: &ScalarExpr,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        if let ScalarExpr::Literal(Value::Int(value)) = inner {
            return Ok(format!("'-{value}'::integer"));
        }
        Ok(self.parenthesize(format!(
            "- {}",
            self.operand(inner, Grouping::Nested, false, scope, subqueries)?
        )))
    }

    pub fn expressions(
        &self,
        expressions: &[ScalarExpr],
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        expressions
            .iter()
            .map(|expression| self.expression(expression, scope, subqueries))
            .collect::<Result<Vec<_>, _>>()
            .map(|items| items.join(", "))
    }

    fn parenthesize(&self, rendered: String) -> String {
        if self.pretty {
            rendered
        } else {
            format!("({rendered})")
        }
    }

    fn operand(
        &self,
        expression: &ScalarExpr,
        parent: Grouping,
        right: bool,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let rendered = self.expression(expression, scope, subqueries)?;
        Ok(
            if self.pretty && !self.grouping(expression)?.simple_under(parent, right) {
                format!("({rendered})")
            } else {
                rendered
            },
        )
    }

    fn grouping(&self, expression: &ScalarExpr) -> Result<Grouping, SQLError> {
        use FunctionDispatch as D;
        Ok(match expression {
            ScalarExpr::Collated { expr, .. } => return self.grouping(expr),
            ScalarExpr::Func {
                binding: Some(binding),
                ..
            } => {
                if let Some((row, visible)) = self.operator_form(binding)? {
                    if !matches!(binding.dispatch, Some(D::AnyOperator | D::AllOperator)) {
                        return Ok(Self::operator_grouping(row, visible));
                    }
                }
                match binding.dispatch {
                    Some(D::NumericOperator(op)) => Grouping::Operator(op.into()),
                    Some(D::Collate { .. } | D::AnyOperator | D::AllOperator) => Grouping::Nested,
                    Some(
                        D::ValueNullTest { .. }
                        | D::BooleanTest(_)
                        | D::IsDistinct
                        | D::ValueIsDistinct
                        | D::JSONExtract { .. },
                    ) => Grouping::GENERIC,
                    Some(D::RowDistinct) => Grouping::Or,
                    Some(D::DistinctNot) => Grouping::Not,
                    _ if binary_function_operator(Some(binding)).is_some() => Grouping::GENERIC,
                    _ => Grouping::Atom,
                }
            }
            ScalarExpr::Or(_) => Grouping::Or,
            ScalarExpr::And(_) | ScalarExpr::Between { .. } => Grouping::And,
            ScalarExpr::Not(_) => Grouping::Not,
            ScalarExpr::Binary { op, .. } => Grouping::Operator((*op).into()),
            ScalarExpr::InList { list, .. } if list.len() != 1 => Grouping::Nested,
            ScalarExpr::UnaryMinus(_) | ScalarExpr::IsNull { .. } | ScalarExpr::InList { .. } => {
                Grouping::GENERIC
            }
            _ => Grouping::Atom,
        })
    }

    pub(super) fn binary(
        &self,
        op: BinaryOp,
        lhs: &ScalarExpr,
        rhs: &ScalarExpr,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let precedence = Grouping::Operator(op.into());
        let left = self.operand(lhs, precedence, false, scope, subqueries)?;
        let right = self.operand(rhs, precedence, true, scope, subqueries)?;
        Ok(self.parenthesize(format!("{left} {} {right}", op.sql())))
    }

    fn in_list(
        &self,
        expr: &ScalarExpr,
        list: &[ScalarExpr],
        negated: bool,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        if let [item] = list {
            return self.binary(
                if negated {
                    BinaryOp::NotEqual
                } else {
                    BinaryOp::Equal
                },
                expr,
                item,
                scope,
                subqueries,
            );
        }
        let left = self.operand(expr, Grouping::Nested, false, scope, subqueries)?;
        Ok(self.parenthesize(format!(
            "{left} {} (ARRAY[{}])",
            if negated { "<> ALL" } else { "= ANY" },
            self.expressions(list, scope, subqueries)?
        )))
    }

    fn subquery(
        &self,
        index: usize,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let query = subqueries.get(index).ok_or_else(|| {
            SQLError::Internal("view subquery index outside query children".into())
        })?;
        self.query(query, &scope.child(), None)
    }

    pub(super) fn cast(
        &self,
        expr: &ScalarExpr,
        ty: &str,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        self.cast_with_origin(expr, ty, false, scope, subqueries)
    }

    fn cast_with_origin(
        &self,
        expr: &ScalarExpr,
        ty: &str,
        implicit: bool,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        if let Some(rendered) = self.coercion(expr, ty, implicit, scope, subqueries)? {
            return Ok(rendered);
        }
        let display = self.type_display(ty)?;
        if let ScalarExpr::Literal(value) = expr {
            if matches!(value, Value::Str(_)) {
                if let Some(constant) = self.literal_cast_constant(value, ty)? {
                    return Ok(constant);
                }
            }
            let ty = type_name(ty);
            if literal_has_type(value, &ty) {
                return literal(value);
            }
            if matches!(value, Value::Str(_) | Value::Null) {
                let value = uqa_sql::render::expression_sql(&Expr::Literal(value.clone()))?;
                return Ok(format!("{value}::{display}"));
            }
        }
        let value = if let ScalarExpr::CompositeRow { items, binding, .. } = expr {
            if matches!(self.resolved_type(ty), Some(ColumnType::Domain { .. })) {
                self.composite_row(items, binding, scope, subqueries, false)?
            } else {
                self.expression(expr, scope, subqueries)?
            }
        } else {
            self.expression(expr, scope, subqueries)?
        };
        // A row constructor coerced to a named type is one `RowExpr`, which prints its type after the row.
        if matches!(expr, ScalarExpr::Row(_))
            && matches!(self.resolved_type(ty), Some(ColumnType::Composite(_)))
        {
            return Ok(format!("{value}::{display}"));
        }
        if self.pretty {
            Ok(format!(
                "{}::{display}",
                self.operand(expr, Grouping::Nested, false, scope, subqueries)?
            ))
        } else {
            Ok(format!("({value})::{display}"))
        }
    }

    /// `get_coercion_expr`'s form of a cast of an `unknown` literal: `coerce_type` reads the literal with the type's input function, passing no type modifier except to `interval`, and the constant prints as `get_const_expr` prints it with the cast's type and modifier (`'11:00:00'::time(3) without time zone`, `'\x79'::bytea`, `1` for `'1'::int`). A type whose input consults the catalog, an enum type and a domain keep the written literal, which their own printing resolves; so does a literal the input function rejects, which the written text shows as it was accepted.
    fn literal_cast_constant(&self, value: &Value, ty: &str) -> Result<Option<String>, SQLError> {
        let Some(resolved) = self.resolved_type(ty) else {
            return Ok(None);
        };
        if matches!(resolved, ColumnType::Domain { .. })
            || uqa_sql::type_resolution::catalog_input_type(&resolved)
            || uqa_sql::expr::enums::is_enum_bearing(&resolved)
        {
            return Ok(None);
        }
        let input_type = if matches!(resolved, ColumnType::IntervalWithFields { .. }) {
            resolved.clone()
        } else {
            resolved.without_type_modifiers()
        };
        let Ok(constant) = uqa_sql::expr::cast_value(value, &input_type.catalog_name()) else {
            return Ok(None);
        };
        self.typed_literal(&constant, ty).map(Some)
    }

    fn value_null_test(
        &self,
        args: &[ScalarExpr],
        binding: Option<&FunctionBinding>,
        negated: bool,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let [argument] = args else {
            return Err(SQLError::Internal("invalid outer NULL test".into()));
        };
        let ty = binding
            .and_then(|binding| binding.argument_types.first())
            .and_then(|name| self.resolved_type(name));
        let mut ty = ty.as_ref();
        while let Some(ColumnType::Domain { base, .. }) = ty {
            ty = Some(base);
        }
        let operator = match (
            matches!(ty, Some(ColumnType::Record | ColumnType::Composite(_))),
            negated,
        ) {
            (true, true) => "IS DISTINCT FROM NULL",
            (true, false) => "IS NOT DISTINCT FROM NULL",
            (false, true) => "IS NOT NULL",
            (false, false) => "IS NULL",
        };
        Ok(self.parenthesize(format!(
            "{} {operator}",
            self.operand(argument, Grouping::Nested, false, scope, subqueries)?
        )))
    }

    fn boolean_test(
        &self,
        args: &[ScalarExpr],
        test: uqa_sql::ast::BooleanTest,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let [argument] = args else {
            return Err(SQLError::Internal("Boolean test takes one input".into()));
        };
        Ok(self.parenthesize(format!(
            "{} {}",
            self.operand(argument, Grouping::Nested, false, scope, subqueries)?,
            test.label(),
        )))
    }

    pub fn function(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        args: &[ScalarExpr],
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        if let Some(text) = self.selected_operator(binding, args, scope, subqueries)? {
            return Ok(text);
        }
        if let Some(
            dispatch @ (FunctionDispatch::ArraySubscripts
            | FunctionDispatch::ArraySlices
            | FunctionDispatch::ArraySlicesWithBounds(_)),
        ) = binding.and_then(|binding| binding.dispatch)
        {
            return self.array_subscripts(dispatch, args, scope, subqueries);
        }
        if binding.and_then(|binding| binding.dispatch) == Some(FunctionDispatch::FieldSelect) {
            return self.field_selection(args, scope, subqueries);
        }
        if let Some(FunctionDispatch::NumericOperator(operator)) =
            binding.and_then(|binding| binding.dispatch)
        {
            return self.numeric_operator(operator, args, scope, subqueries);
        }
        if let Some(symbol) = binding
            .and_then(|binding| binding.dispatch)
            .and_then(FunctionDispatch::json_extraction_symbol)
        {
            return self.json_operator(symbol, args, scope, subqueries);
        }
        match binding.and_then(|binding| binding.dispatch) {
            Some(FunctionDispatch::BinaryCast(key) | FunctionDispatch::InputOutputCast(key)) => {
                let [argument] = args else {
                    return Err(SQLError::Internal("invalid cast operand".into()));
                };
                let target = self.type_by_oid(key.target.get())?;
                return self.cast(argument, &target.catalog_name(), scope, subqueries);
            }
            Some(FunctionDispatch::DistinctNot) => {
                let [argument] = args else {
                    return Err(SQLError::Internal("invalid distinct negation".into()));
                };
                return self.negation(argument, scope, subqueries);
            }
            Some(FunctionDispatch::RowDistinct) => {
                return self.boolean_expression(args, false, scope, subqueries);
            }
            Some(FunctionDispatch::BooleanTest(test)) => {
                return self.boolean_test(args, test, scope, subqueries);
            }
            Some(FunctionDispatch::XMLParse {
                document,
                preserve_whitespace,
            }) => {
                return uqa_sql::xml::parse_expression_sql(
                    args,
                    document,
                    preserve_whitespace,
                    |value| self.expression(value, scope, subqueries),
                );
            }
            Some(FunctionDispatch::ValueNullTest { negated }) => {
                return self.value_null_test(args, binding, negated, scope, subqueries);
            }
            // `get_rule_expr` prints a `DistinctExpr` as an operator.
            Some(FunctionDispatch::IsDistinct | FunctionDispatch::ValueIsDistinct) => {
                return self.distinct_operator(args, scope, subqueries);
            }
            // A `ScalarArrayOpExpr`: the operator, then `ANY` or `ALL` over the parenthesized array.
            Some(dispatch @ (FunctionDispatch::AnyOperator | FunctionDispatch::AllOperator)) => {
                return self.quantified_operator(dispatch, args, None, scope, subqueries);
            }
            _ => {}
        }
        if let [left, right] = args {
            if let Some(operator) = binary_function_operator(binding) {
                return Ok(self.parenthesize(format!(
                    "{} {operator} {}",
                    self.operand(left, Grouping::GENERIC, false, scope, subqueries)?,
                    self.operand(right, Grouping::GENERIC, true, scope, subqueries)?
                )));
            }
        }
        self.function_call(name, binding, args, scope, subqueries)
    }

    fn function_call(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        args: &[ScalarExpr],
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        if let Some(target) = binding.and_then(FunctionBinding::model_scan) {
            return self.model_call(target, name, args, scope, subqueries);
        }
        let name = self.function_name(name, binding)?;
        if binding.is_some_and(FunctionBinding::has_packed_json_path) {
            return self.json_path_call(&name, args, scope, subqueries);
        }
        let variadic = binding.and_then(uqa_sql::expr::variadic_any::first_variadic_argument);
        let arguments = args
            .iter()
            .enumerate()
            .map(|(index, argument)| {
                let decoded = uqa_sql::scalar_call_argument(argument)?;
                if let Some(name) = decoded.name {
                    return Ok(format!(
                        "{} => {}",
                        quote_ident(name),
                        self.expression(decoded.value, scope, subqueries)?
                    ));
                }
                if let ScalarExpr::Literal(value) = argument {
                    let unknown = matches!(value, Value::Str(_) | Value::Null);
                    if variadic.is_some_and(|first| index >= first) {
                        if unknown {
                            return uqa_sql::render::expression_sql(&Expr::Literal(value.clone()));
                        }
                    } else if let Some(ty) =
                        binding.and_then(|binding| binding.argument_types.get(index))
                    {
                        // A selected concrete parameter can widen a numeric
                        // constant. The cast is part of the stored call.
                        if unknown
                            || (matches!(value, Value::Int(_) | Value::Decimal(_))
                                && self.resolved_type(ty).is_some())
                        {
                            return self.cast(argument, ty, scope, subqueries);
                        }
                    }
                }
                self.expression(argument, scope, subqueries)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(format!("{name}({})", arguments.join(", ")))
    }

    fn model_call(
        &self,
        target: uqa_sql::catalog::extensions::BoundModelScan,
        name: &str,
        args: &[ScalarExpr],
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let (key, _, scan) = self.catalog.bound_scan(target)?;
        let (namespace, local) = uqa_sql::catalog::extensions::StoredModelInstance::split_key(key)
            .ok_or_else(|| SQLError::Internal("invalid model instance name".into()))?;
        let schema = crate::catalog::namespaces::schema_name(self.catalog, namespace)?;
        let qualified = format!("{}.{}", quote_ident(&schema), quote_ident(local));
        let mut values = vec![
            literal(&Value::Str(qualified))?,
            literal(&Value::Str(quote_ident(&scan.operation.name)))?,
        ];
        for expression in args.iter().skip(values.len()) {
            values.push(self.expression(expression, scope, subqueries)?);
        }
        Ok(format!(
            "{}({})",
            self.function_name(name, None)?,
            values.join(", ")
        ))
    }

    fn function_name(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
    ) -> Result<String, SQLError> {
        if let Some(kind) = uqa_sql::ast::ConditionalExpression::for_call(name, binding) {
            return Ok(kind.name().to_ascii_uppercase());
        }
        if let Some(oid) = binding.and_then(|selected| selected.builtin_oid) {
            if let Some(parts) = self.alias_output()?.selected_name_parts(oid) {
                return Ok(parts
                    .iter()
                    .map(|part| quote_ident(part))
                    .collect::<Vec<_>>()
                    .join("."));
            }
        }
        // Stored calls retain object identity across routine and schema renames.
        let name = binding
            .filter(|binding| !binding.builtin)
            .and_then(|binding| binding.object_id)
            .and_then(|identity| {
                self.catalog
                    .snapshot()
                    .definitions
                    .sql_user_functions
                    .values()
                    .flatten()
                    .find(|function| function.def.object_id == Some(identity))
            })
            .map_or(name, |function| function.def.name.as_str());
        let (schema, local) =
            super::RelationIdentity::parse_reference(name).map_err(SQLError::Internal)?;
        if let Some(binding) = binding {
            if let Some(schema) = schema.as_deref().or_else(|| {
                binding
                    .builtin
                    .then_some(uqa_sql::catalog::PG_CATALOG_SCHEMA)
            }) {
                let argument_types = binding
                    .argument_types
                    .iter()
                    .map(|ty| super::super::regtypes::catalog_routine_type_oid(self.catalog, ty))
                    .collect::<Vec<_>>();
                if let Some(parts) =
                    self.alias_output()?
                        .routine_name_parts(schema, &local, &argument_types)
                {
                    return Ok(parts
                        .iter()
                        .map(|part| quote_ident(part))
                        .collect::<Vec<_>>()
                        .join("."));
                }
                if binding.builtin && schema == uqa_sql::catalog::PG_CATALOG_SCHEMA {
                    return Ok(quote_ident(&local));
                }
            }
        }
        let Some(schema) = schema else {
            return Ok(quote_ident(&local));
        };
        if schema == uqa_sql::catalog::PG_CATALOG_SCHEMA && binding.is_none() {
            return Ok(quote_ident(&local));
        }
        if let Some(binding) = binding {
            let visible = self
                .catalog
                .sql_functions(&self.dynamic, &quote_ident(&local))?
                .unwrap_or_default();
            if visible
                .iter()
                .any(|function| function.def.object_id == binding.object_id)
            {
                return Ok(quote_ident(&local));
            }
        }
        Ok(format!("{}.{}", quote_ident(&schema), quote_ident(&local)))
    }

    fn negation(
        &self,
        inner: &ScalarExpr,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        Ok(self.parenthesize(format!(
            "NOT {}",
            self.operand(inner, Grouping::Not, false, scope, subqueries)?
        )))
    }

    fn aggregate(
        &self,
        expression: &ScalarExpr,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let ScalarExpr::Func {
            order_syntax,
            name,
            binding,
            args,
            distinct,
            order_by,
            filter,
        } = expression
        else {
            unreachable!()
        };
        let spelling = order_syntax.rendering(binding.as_ref());
        if spelling.is_sql_syntax() {
            return uqa_sql::render::standard_function_sql(
                spelling,
                args,
                |source| {
                    use uqa_sql::ast::FunctionCallSyntax as S;
                    if matches!(spelling, S::IsNormalized | S::TimeZone) {
                        self.operand(source, Grouping::Nested, false, scope, subqueries)
                    } else {
                        self.expression(source, scope, subqueries)
                    }
                },
                |mut field| {
                    while let ScalarExpr::Cast { expr, .. } = field {
                        field = expr;
                    }
                    match field {
                        ScalarExpr::Literal(Value::Str(value))
                        | ScalarExpr::TypedLiteral {
                            value: Value::Str(value),
                            ..
                        } => Ok(value.as_str()),
                        _ => Err(SQLError::Internal(
                            "SQL syntax operand is not a text constant".into(),
                        )),
                    }
                },
                false,
            );
        }
        let mut rendered = self.function(name, binding.as_ref(), args, scope, subqueries)?;
        if *distinct {
            let start = rendered
                .find('(')
                .expect("function has opening parenthesis")
                + 1;
            rendered.insert_str(start, "DISTINCT ");
        }
        if !order_by.is_empty() {
            let order = order_by
                .iter()
                .map(|order| {
                    self.order_expression(
                        &order.expr,
                        order.descending,
                        order.nulls,
                        scope,
                        subqueries,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            if *order_syntax == uqa_sql::ast::FunctionOrderSyntax::WithinGroup {
                write!(rendered, " WITHIN GROUP (ORDER BY {})", order.join(", "))
                    .expect("writing to a String cannot fail");
            } else {
                rendered.pop();
                write!(rendered, " ORDER BY {})", order.join(", "))
                    .expect("writing to a String cannot fail");
            }
        }
        if let Some(filter) = filter {
            write!(
                rendered,
                " FILTER (WHERE {})",
                self.expression(filter, scope, subqueries)?
            )
            .expect("writing to a String cannot fail");
        }
        Ok(rendered)
    }

    fn case(
        &self,
        base: Option<&ScalarExpr>,
        when: &[(ScalarExpr, ScalarExpr)],
        otherwise: Option<&ScalarExpr>,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        if !self.indent {
            return self.inline_case(base, when, otherwise, scope, subqueries);
        }
        // A standalone expression starts at indentation level zero; query clauses indent their expressions one level.
        let indent = " ".repeat(if self.standalone {
            scope.indent
        } else {
            scope.indent + 8
        });
        let mut rendered = format!("\n{indent}CASE");
        if let Some(base) = base {
            rendered.push(' ');
            rendered.push_str(&self.expression(base, scope, subqueries)?);
        }
        for (condition, value) in when {
            write!(
                rendered,
                "\n{indent}    WHEN {} THEN {}",
                self.expression(condition, scope, subqueries)?,
                self.expression(value, scope, subqueries)?
            )
            .expect("writing to a String cannot fail");
        }
        if let Some(otherwise) = otherwise {
            write!(
                rendered,
                "\n{indent}    ELSE {}",
                self.expression(otherwise, scope, subqueries)?
            )
            .expect("writing to a String cannot fail");
        }
        write!(rendered, "\n{indent}END").expect("writing to a String cannot fail");
        Ok(rendered)
    }

    /// `CASE` as `get_rule_expr` prints it without `PRETTYFLAG_INDENT`, on one line.
    fn inline_case(
        &self,
        base: Option<&ScalarExpr>,
        when: &[(ScalarExpr, ScalarExpr)],
        otherwise: Option<&ScalarExpr>,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let mut rendered = String::from("CASE");
        if let Some(base) = base {
            rendered.push(' ');
            rendered.push_str(&self.expression(base, scope, subqueries)?);
        }
        for (condition, value) in when {
            write!(
                rendered,
                " WHEN {} THEN {}",
                self.expression(condition, scope, subqueries)?,
                self.expression(value, scope, subqueries)?
            )
            .expect("writing to a String cannot fail");
        }
        if let Some(otherwise) = otherwise {
            write!(
                rendered,
                " ELSE {}",
                self.expression(otherwise, scope, subqueries)?
            )
            .expect("writing to a String cannot fail");
        }
        rendered.push_str(" END");
        Ok(rendered)
    }
}

pub(super) fn literal(value: &Value) -> Result<String, SQLError> {
    match value {
        Value::Str(value) => Ok(format!("'{}'::text", value.replace('\'', "''"))),
        Value::Int(value) if i32::try_from(*value).is_err() => Ok(format!("'{value}'::bigint")),
        Value::Int(value) if *value < 0 => Ok(format!("'{value}'::integer")),
        Value::Decimal(value) if !value.is_nan() && !value.is_infinite() => {
            let value = value.to_sql_string();
            if value.starts_with('-') || !value.contains('.') {
                Ok(format!("'{value}'::numeric"))
            } else {
                Ok(value)
            }
        }
        _ => uqa_sql::render::expression_sql(&Expr::Literal(value.clone())),
    }
}

fn literal_has_type(value: &Value, ty: &str) -> bool {
    match value {
        Value::Int(value) => {
            if i32::try_from(*value).is_ok() {
                ty == "integer"
            } else {
                ty == "bigint"
            }
        }
        Value::Decimal(_) => ty == "numeric",
        Value::Bool(_) => ty == "boolean",
        Value::Temporal(value) => match value {
            uqa_core::TemporalValue::Date { .. } => ty == "date",
            uqa_core::TemporalValue::Time { .. } => ty == "time" || ty == "time without time zone",
            uqa_core::TemporalValue::TimeTz { .. } => ty == "time with time zone",
            uqa_core::TemporalValue::Timestamp { .. } => {
                ty == "timestamp" || ty == "timestamp without time zone"
            }
            uqa_core::TemporalValue::TimestampTz { .. } => ty == "timestamp with time zone",
            uqa_core::TemporalValue::Interval { .. } => ty == "interval",
        },
        Value::Json(_) => ty == "json",
        Value::JsonB(_) => ty == "jsonb",
        _ => false,
    }
}

/// `format_type_with_typemod` of a stored built-in type name: the SQL spelling with its modifier (`integer`, `character varying(3)`, `time(3) without time zone`), or the name as written when it is not a built-in type.
pub(super) fn type_name(ty: &str) -> String {
    ColumnType::from_sql_name(ty).map_or_else(|_| ty.to_string(), |resolved| resolved.sql_name())
}

#[derive(Clone, Copy)]
enum Grouping {
    Atom,
    Operator(OperatorGrouping),
    Or,
    And,
    Not,
    Nested,
}

impl Grouping {
    const GENERIC: Self = Self::Operator(OperatorGrouping::Other);

    /// `PostgreSQL` treats operators and Boolean expressions as separate
    /// families. A comparison never inherits arithmetic precedence.
    fn simple_under(self, parent: Self, right: bool) -> bool {
        match (self, parent) {
            (Self::Atom, _)
            | (Self::Operator(_), Self::Or | Self::And | Self::Not)
            | (Self::Or, Self::Or)
            | (Self::And | Self::Not, Self::And | Self::Or) => true,
            (Self::Operator(child), Self::Operator(parent)) => parent.permits(child, right),
            _ => false,
        }
    }
}

fn binary_function_operator(binding: Option<&FunctionBinding>) -> Option<&'static str> {
    if let Some(FunctionDispatch::Pattern { operator, .. }) =
        binding.and_then(|binding| binding.dispatch)
    {
        return Some(operator.symbol());
    }
    if binding
        .and_then(|binding| binding.dispatch)
        .is_some_and(FunctionDispatch::is_concatenation)
    {
        return Some("||");
    }
    None
}

/// Whether a function node prints as a call, `name(arguments)`, rather than as subscripts or an operator.
pub(super) fn prints_as_call(binding: Option<&FunctionBinding>, argument_count: usize) -> bool {
    if binding.and_then(FunctionBinding::operator_oid).is_some() {
        return false;
    }
    let printed_otherwise = matches!(
        binding.and_then(|binding| binding.dispatch),
        Some(
            FunctionDispatch::ArraySubscripts
                | FunctionDispatch::ArraySlices
                | FunctionDispatch::ArraySlicesWithBounds(_)
                | FunctionDispatch::FieldSelect
                | FunctionDispatch::NumericOperator(_)
                | FunctionDispatch::JSONExtract { .. }
                | FunctionDispatch::Collate { .. }
        )
    ) || (argument_count == 2
        && binary_function_operator(binding).is_some());
    !printed_otherwise
}
