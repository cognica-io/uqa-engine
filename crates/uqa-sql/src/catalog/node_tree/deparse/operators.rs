//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Operator grouping and explicit or implicit function notation.

use super::{atom, invalid, list, parentheses, values, Field, Node, Renderer, SQLError};
use crate::catalog::operators::{builtin_operator, OperatorGrouping};
use pg_query::protobuf::CoercionForm;

impl Renderer<'_> {
    pub(super) fn boolean_test(&self, node: &Node, outer: bool) -> Result<String, SQLError> {
        let test = crate::ast::BooleanTest::from_catalog_code(node.integer("booltesttype")?)
            .ok_or_else(|| invalid("invalid Boolean test"))?;
        Ok(parentheses(
            format!(
                "{} {}",
                self.field(node.field("arg")?, false)?,
                test.label()
            ),
            !outer,
        ))
    }

    pub(super) fn null_test(&self, node: &Node, outer: bool) -> Result<String, SQLError> {
        let scalar_row_test =
            !node.boolean("argisrow")? && self.is_record_argument(node.field("arg")?)?;
        let operator = match (node.integer("nulltesttype")?, scalar_row_test) {
            (0, false) => "IS NULL",
            (1, false) => "IS NOT NULL",
            (0, true) => "IS NOT DISTINCT FROM NULL",
            (1, true) => "IS DISTINCT FROM NULL",
            _ => return Err(invalid("invalid null test")),
        };
        Ok(parentheses(
            format!("{} {operator}", self.field(node.field("arg")?, false)?),
            !outer,
        ))
    }

    pub(super) fn operator(&self, node: &Node, outer: bool) -> Result<String, SQLError> {
        if let [argument] = list(node, "args")? {
            let operator = crate::type_resolution::unary_operator_by_oid(node.integer("opno")?)
                .ok_or_else(|| invalid("unknown unary operator"))?;
            return Ok(parentheses(
                format!("{} {}", operator.name, self.field(argument, false)?),
                !outer,
            ));
        }
        let operator = crate::type_resolution::binary_operator_by_oid(node.integer("opno")?)
            .ok_or_else(|| invalid("unknown catalog expression operator"))?;
        let grouping = if node.kind == "DISTINCTEXPR" {
            OperatorGrouping::Other
        } else {
            operator_grouping(node)?
        };
        let [left, right] = list(node, "args")? else {
            return Err(invalid("invalid binary operator operands"));
        };
        Ok(parentheses(
            format!(
                "{} {} {}",
                self.arithmetic_operand(left, grouping, false)?,
                if node.kind == "DISTINCTEXPR" {
                    "IS DISTINCT FROM"
                } else {
                    operator.name
                },
                self.arithmetic_operand(right, grouping, true)?
            ),
            !outer,
        ))
    }

    fn arithmetic_operand(
        &self,
        argument: &Field,
        parent: OperatorGrouping,
        right: bool,
    ) -> Result<String, SQLError> {
        let simple = match argument {
            Field::Node(node) if node.kind == "OPEXPR" => {
                parent.permits(operator_grouping(node)?, right)
            }
            _ => false,
        };
        self.field(argument, self.pretty && simple)
    }

    pub(super) fn function(&self, node: &Node) -> Result<String, SQLError> {
        let args = list(node, "args")?;
        let format = node.native_enum::<CoercionForm>("funcformat")?;
        if matches!(
            format,
            CoercionForm::CoerceExplicitCast | CoercionForm::CoerceImplicitCast
        ) {
            let arg = args
                .first()
                .ok_or_else(|| invalid("cast function has no argument"))?;
            let modifier = super::types::result_modifier(node)?;
            return self.cast(arg, node.integer("funcresulttype")?, modifier);
        }
        if format == CoercionForm::CoerceSqlSyntax {
            let syntax = crate::catalog::function_syntax::stored_call(node.integer("funcid")?)
                .ok_or_else(|| {
                    SQLError::Unsupported(format!(
                        "catalog function syntax format {}",
                        format as i32
                    ))
                })?;
            if syntax.is_sql_syntax() {
                return crate::render::standard_function_sql(
                    syntax,
                    args,
                    |item| self.field(item, false),
                    Self::syntax_literal,
                    false,
                );
            }
        } else if format != CoercionForm::CoerceExplicitCall {
            return Err(invalid("invalid function coercion format"));
        }
        let name = self.routine_name(node.integer("funcid")?)?;
        let mut arguments = args
            .iter()
            .map(|arg| self.field(arg, self.pretty))
            .collect::<Result<Vec<_>, _>>()?;
        Self::variadic_argument(&mut arguments, node.boolean("funcvariadic")?)?;
        Ok(format!("{name}({})", arguments.join(", ")))
    }

    pub(super) fn routine_name(&self, oid: i64) -> Result<String, SQLError> {
        Ok(self
            .names
            .routine(oid)?
            .iter()
            .map(|part| crate::expr::quote_ident(part))
            .collect::<Vec<_>>()
            .join("."))
    }

    pub(super) fn variadic_argument(
        arguments: &mut [String],
        variadic: bool,
    ) -> Result<(), SQLError> {
        if variadic {
            arguments
                .last_mut()
                .ok_or_else(|| invalid("variadic call has no argument"))?
                .insert_str(0, "VARIADIC ");
        }
        Ok(())
    }

    fn syntax_literal(item: &Field) -> Result<&str, SQLError> {
        let Field::Node(field) = item else {
            return Err(invalid("invalid SQL syntax operand"));
        };
        if field.kind != "CONST"
            || field.integer("consttype")? != 25
            || field.boolean("constisnull")?
            || field.boolean("constbyval")?
        {
            return Err(invalid("SQL syntax operand is not a text constant"));
        }
        let Field::Datum { length, bytes } = field.field("constvalue")? else {
            return Err(invalid("SQL syntax operand has no Datum"));
        };
        std::str::from_utf8(values::varlena_payload(*length, bytes)?)
            .map_err(|_| invalid("invalid UTF-8 in SQL syntax operand"))
    }

    pub(super) fn boolean(&self, node: &Node, outer: bool) -> Result<String, SQLError> {
        let args = list(node, "args")?;
        let operator = atom(node, "boolop")?;
        let value = match operator {
            "not" if args.len() == 1 => {
                let grouping = matches!(&args[0], Field::Node(node) if node.kind == "BOOLEXPR");
                let row_comparison = self.pretty
                    && matches!(&args[0], Field::Node(node) if node.kind == "ROWCOMPAREEXPR");
                format!(
                    "NOT {}",
                    parentheses(
                        self.field(&args[0], self.pretty && !grouping)?,
                        row_comparison
                    )
                )
            }
            "and" | "or" => {
                let join = if operator == "and" { " AND " } else { " OR " };
                args.iter()
                    .map(|arg| {
                        let grouping = matches!(arg, Field::Node(node)
                                    if node.kind == "BOOLEXPR"
                                        && operator == "and"
                                        && atom(node, "boolop").is_ok_and(|child| child == "or"));
                        self.field(arg, self.pretty && !grouping)
                    })
                    .collect::<Result<Vec<_>, _>>()?
                    .join(join)
            }
            _ => return Err(invalid("invalid boolean expression operands")),
        };
        Ok(parentheses(value, !outer))
    }
}

fn operator_grouping(node: &Node) -> Result<OperatorGrouping, SQLError> {
    let oid = u32::try_from(node.integer("opno")?).map_err(|_| invalid("invalid operator OID"))?;
    builtin_operator(oid)
        .map(|operator| operator.grouping())
        .ok_or_else(|| invalid("unknown operator"))
}
