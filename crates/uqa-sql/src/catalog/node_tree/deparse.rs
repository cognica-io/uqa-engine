//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reconstruct SQL from typed catalog nodes using the caller's catalog names.

use super::{invalid, list, number_list, types, values, values::prefix, Field, Node};
use crate::SQLError;

mod aggregates;
mod bodies;
mod coercions;
mod control;
mod fields;
mod operators;
mod partition;
mod ranges;
mod relation;
mod rows;
mod subqueries;
mod subscripts;

pub use bodies::return_body;
pub use relation::validate_relation;

#[cfg(test)]
mod tests;

/// Current catalog names of a relation referenced by a stored range-table entry.
pub struct RangeRelation {
    pub identity: uqa_core::RelationIdentity,
    pub visible: bool,
    pub columns: Vec<(i16, String)>,
}

pub trait ExpressionNames {
    fn column(&self, attribute: i64) -> Result<String, SQLError>;
    /// The relation supplied to the expression renderer, when it has one.
    fn enclosing_relation(&self) -> Option<&str> {
        None
    }

    /// The current local relation name used by a whole-row Var.
    fn relation_name(&self) -> Result<String, SQLError> {
        self.enclosing_relation()
            .map(str::to_owned)
            .ok_or_else(|| invalid("whole-row reference requires its relation name"))
    }

    fn range_relation(&self, oid: i64) -> Result<RangeRelation, SQLError> {
        Err(invalid(format!("unknown catalog relation OID {oid}")))
    }
    fn routine(&self, oid: i64) -> Result<Vec<String>, SQLError>;
    fn type_name(&self, oid: i64, modifier: i64) -> Result<String, SQLError>;

    /// Current SQL-visible name of a selected collation identity.
    fn collation(&self, oid: i64) -> Result<Vec<String>, SQLError> {
        crate::catalog::collations::builtin_collation_name(oid)
            .map(|name| vec![name.into()])
            .ok_or_else(|| invalid("unknown collation identity"))
    }

    /// Type identities and current output metadata for admitted physical constants.
    fn value_catalog(&self) -> Option<&dyn crate::expr::SQLValueCatalog> {
        None
    }

    /// The invoking session's string-literal rule for reconstructed SQL.
    fn standard_conforming_strings(&self) -> Result<bool, SQLError> {
        Ok(true)
    }

    /// SQL spelling of an external parameter after the renderer validates its positive number.
    fn parameter(&self, number: i64) -> Result<String, SQLError> {
        Ok(format!("${number}"))
    }
}

pub fn expression(
    value: &Field,
    names: &dyn ExpressionNames,
    pretty: bool,
) -> Result<String, SQLError> {
    let renderer = Renderer {
        names,
        pretty,
        indent: 0,
        scope: None,
    };
    match value {
        Field::List(values) => values
            .iter()
            .map(|value| renderer.field(coercions::implicit_cast_input(value)?, pretty))
            .collect::<Result<Vec<_>, _>>()
            .map(|values| values.join(", ")),
        _ => renderer.field(coercions::implicit_cast_input(value)?, pretty),
    }
}

struct Renderer<'a> {
    names: &'a dyn ExpressionNames,
    pretty: bool,
    indent: usize,
    scope: Option<&'a ranges::QueryScope<'a>>,
}

impl Renderer<'_> {
    fn field(&self, value: &Field, outer: bool) -> Result<String, SQLError> {
        match value {
            Field::Node(node) => self.node(node, outer),
            Field::List(values) => values
                .iter()
                .map(|value| self.field(value, outer))
                .collect::<Result<Vec<_>, _>>()
                .map(|values| values.join(", ")),
            _ => Err(invalid("expected an expression node")),
        }
    }

    fn node(&self, node: &Node, outer: bool) -> Result<String, SQLError> {
        match node.kind.as_str() {
            "COERCETODOMAINVALUE" => Ok("VALUE".into()),
            "VAR" => self.variable(node).map(|(sql, _)| sql),
            "SUBLINK" => Ok(parentheses(self.sublink(node)?, self.pretty && !outer)),
            "PARAM" => self.parameter(node),
            "SUBSCRIPTINGREF" => self.array_access(node),
            "FIELDSELECT" => self.field_select(node),
            "CONST" => self.constant(node),
            "PARTITIONBOUNDSPEC" => self.partition_bound(node),
            "COLLATEEXPR" => self.collate(node, outer),
            "OPEXPR" | "DISTINCTEXPR" => self.operator(node, outer),
            "ROWEXPR" => self.row(node),
            "ROWCOMPAREEXPR" => self.row_comparison(node),
            "NULLIFEXPR" => {
                let [left, right] = list(node, "args")? else {
                    return Err(invalid("invalid NULLIF operands"));
                };
                Ok(format!(
                    "NULLIF({}, {})",
                    self.field(left, self.pretty)?,
                    self.field(right, self.pretty)?
                ))
            }
            "SQLVALUEFUNCTION" => sql_value(node),
            "FUNCEXPR" => self.function(node),
            "AGGREF" => self.aggregate(node),
            "NAMEDARGEXPR" => Ok(format!(
                "{} => {}",
                crate::expr::quote_ident(atom(node, "name")?),
                self.field(node.field("arg")?, self.pretty)?
            )),
            "RELABELTYPE" | "COERCEVIAIO" | "COERCETODOMAIN" | "ARRAYCOERCEEXPR" => {
                self.coercion(node, outer)
            }
            "BOOLEXPR" => self.boolean(node, outer),
            "BOOLEANTEST" => self.boolean_test(node, outer),
            "NULLTEST" => self.null_test(node, outer),
            "XMLEXPR" if node.integer("op")? == super::XML_PARSE_OPERATION => self.xml_parse(node),
            "COALESCEEXPR" | "MINMAXEXPR" => {
                let name = match node.kind.as_str() {
                    "COALESCEEXPR" => "COALESCE",
                    _ => match node.integer("op")? {
                        0 => "GREATEST",
                        1 => "LEAST",
                        _ => return Err(invalid("invalid minimum/maximum expression")),
                    },
                };
                let arguments = list(node, "args")?
                    .iter()
                    .map(|arg| self.field(arg, self.pretty))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(format!("{name}({})", arguments.join(", ")))
            }
            "ARRAYEXPR" => {
                let elements = list(node, "elements")?
                    .iter()
                    .map(|arg| self.field(arg, self.pretty))
                    .collect::<Result<Vec<_>, _>>()?;
                if elements.is_empty() {
                    return Ok(format!(
                        "ARRAY[]::{}",
                        self.names.type_name(node.integer("array_typeid")?, -1)?
                    ));
                }
                Ok(format!("ARRAY[{}]", elements.join(", ")))
            }
            "CASEEXPR" => self.case(node),
            "SCALARARRAYOPEXPR" => {
                let operator =
                    crate::type_resolution::binary_operator_by_oid(node.integer("opno")?)
                        .ok_or_else(|| invalid("unknown scalar-array operator"))?;
                let [left, right] = list(node, "args")? else {
                    return Err(invalid("invalid scalar-array operands"));
                };
                let quantifier = if node.boolean("useOr")? { "ANY" } else { "ALL" };
                Ok(parentheses(
                    format!(
                        "{} {} {quantifier} ({})",
                        self.field(left, false)?,
                        operator.name,
                        self.field(right, false)?
                    ),
                    !outer,
                ))
            }
            _ => Err(SQLError::Unsupported(format!(
                "catalog expression deparser for {}",
                node.kind
            ))),
        }
    }

    fn variable(&self, node: &Node) -> Result<(String, String), SQLError> {
        let index = node.integer("varno")?;
        let number = node.integer("varattno")?;
        let levels = usize::try_from(node.integer("varlevelsup")?)
            .map_err(|_| invalid("invalid query level in stored expression"))?;
        let mut target = self.scope;
        for _ in 0..levels {
            target = target
                .ok_or_else(|| invalid("invalid query level in stored expression"))?
                .parent;
        }
        if let Some(target) = target {
            return target.variable(node, self.scope.is_some_and(|scope| scope.qualify));
        }
        if index != 1 {
            return Err(invalid("invalid varno in stored expression"));
        }
        if number == 0 {
            let relation = self.names.relation_name()?;
            return Ok((
                format!("{}.*", crate::expr::quote_ident(&relation)),
                relation,
            ));
        }
        let column = match crate::schema::columns::system_attribute_name(number) {
            Some(name) => name.into(),
            None => self.names.column(number)?,
        };
        let quoted = crate::expr::quote_ident(&column);
        let sql = if self.scope.is_some() {
            format!(
                "{}.{quoted}",
                crate::expr::quote_ident(&self.names.relation_name()?)
            )
        } else {
            quoted
        };
        Ok((sql, column))
    }

    fn parameter(&self, node: &Node) -> Result<String, SQLError> {
        let number = node.integer("paramid")?;
        if node.integer("paramkind")? != 0 || number <= 0 {
            return Err(invalid("invalid external parameter in stored expression"));
        }
        self.names.parameter(number)
    }

    fn collate(&self, node: &Node, outer: bool) -> Result<String, SQLError> {
        let name = self
            .names
            .collation(node.integer("collOid")?)?
            .iter()
            .map(|name| crate::expr::quote_ident(name))
            .collect::<Vec<_>>()
            .join(".");
        Ok(parentheses(
            format!("{} COLLATE {name}", self.field(node.field("arg")?, false)?),
            !outer,
        ))
    }

    fn xml_parse(&self, node: &Node) -> Result<String, SQLError> {
        let [argument, space] = list(node, "args")? else {
            return Err(invalid("invalid XMLPARSE input"));
        };
        let document = match node.integer("xmloption")? {
            0 => true,
            1 => false,
            _ => return Err(invalid("invalid XMLPARSE document mode")),
        };
        let option = space.as_node()?;
        if option.kind != "CONST"
            || option.integer("consttype")?
                != crate::catalog::type_metadata::pg_type_oid(&crate::ColumnType::Boolean)
            || option.boolean("constisnull")?
            || !option.boolean("constbyval")?
        {
            return Err(invalid("invalid XMLPARSE whitespace option"));
        }
        let Field::Datum { length: 1, bytes } = option.field("constvalue")? else {
            return Err(invalid("invalid XMLPARSE whitespace datum"));
        };
        crate::xml::parse_expression_sql(
            std::slice::from_ref(argument),
            document,
            boolean_datum(bytes)?,
            |source| self.field(source, self.pretty),
        )
    }

    fn constant(&self, node: &Node) -> Result<String, SQLError> {
        self.constant_labeled(node, true)
    }

    fn constant_labeled(&self, node: &Node, show_type: bool) -> Result<String, SQLError> {
        let oid = node.integer("consttype")?;
        let modifier = node.integer("consttypmod")?;
        let type_name = || self.names.type_name(oid, modifier);
        if node.boolean("constisnull")? {
            return if show_type {
                Ok(format!("NULL::{}", type_name()?))
            } else {
                Ok("NULL".into())
            };
        }
        let Field::Datum { length, bytes } = node.field("constvalue")? else {
            return Err(invalid("constant has no Datum"));
        };
        if node.boolean("constbyval")? && (bytes.len() != 8 || !matches!(*length, 1 | 2 | 4 | 8)) {
            return Err(invalid("invalid by-value Datum length"));
        }
        let quoted = |value: &str| self.constant_literal(value, node, show_type);
        if oid == i64::from(crate::catalog::operators::OperandType::Tid as u32)
            || oid == crate::catalog::type_metadata::pg_type_oid(&crate::ColumnType::JSONPath)
        {
            return quoted(&values::scalar_text(node)?);
        }
        match oid {
            oid if oid == crate::ast::ExpressionPseudoType::Unknown as i64 => {
                self.constant_literal(values::unknown_text(node)?, node, false)
            }
            16 => Ok(boolean_datum(bytes)?.to_string()),
            20 | 21 | 23 | 26 | 28 => {
                let value = match oid {
                    21 => i64::from(i16::from_le_bytes(prefix(bytes)?)),
                    23 => i64::from(i32::from_le_bytes(prefix(bytes)?)),
                    26 | 28 => i64::from(u32::from_le_bytes(prefix(bytes)?)),
                    _ => i64::from_le_bytes(prefix(bytes)?),
                };
                if oid == 23 && value >= 0 {
                    Ok(value.to_string())
                } else {
                    quoted(&value.to_string())
                }
            }
            700 => quoted(&crate::expr::format_real(f32::from_le_bytes(prefix(
                bytes,
            )?))),
            701 => quoted(&uqa_core::format_float_pg(f64::from_le_bytes(prefix(
                bytes,
            )?))),
            18 => {
                let byte = *bytes
                    .first()
                    .ok_or_else(|| invalid("empty character Datum"))?;
                quoted(&crate::expr::internal_char::output_with_control(
                    byte,
                    &uqa_core::memory::ProductionControl::uncontrolled(),
                )?)
            }
            19 => {
                let end = bytes
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(bytes.len());
                quoted(
                    std::str::from_utf8(&bytes[..end])
                        .map_err(|_| invalid("invalid name Datum"))?,
                )
            }
            25 | 1042 | 1043 | 1790 => quoted(
                std::str::from_utf8(values::varlena_payload(*length, bytes)?)
                    .map_err(|_| invalid("invalid string Datum"))?,
            ),
            17 | 114 | 2950 | 3802 => quoted(&values::scalar_text(node)?),
            1700 => {
                let text = values::numeric::decode(values::varlena_payload(*length, bytes)?)?;
                if text.as_bytes().first().is_some_and(u8::is_ascii_digit) && text.contains('.') {
                    if modifier < 0 || !show_type {
                        Ok(text)
                    } else {
                        Ok(format!("{text}::{}", type_name()?))
                    }
                } else {
                    quoted(&text)
                }
            }
            1082 | 1083 | 1114 | 1184 | 1186 | 1266 => quoted(&crate::expr::value_to_string(
                &uqa_core::Value::Temporal(values::temporal::decode(bytes, oid)?),
            )?),
            _ => match values::catalog_text(node, self.names.value_catalog())? {
                Some(text) => quoted(&text),
                None => Err(SQLError::Unsupported(format!(
                    "catalog expression Datum deparser for type {oid}"
                ))),
            },
        }
    }
    fn constant_literal(
        &self,
        value: &str,
        node: &Node,
        show_type: bool,
    ) -> Result<String, SQLError> {
        let mut output = String::new();
        crate::expr::append_sql_literal(
            &mut output,
            value,
            self.names.standard_conforming_strings()?,
        );
        if show_type {
            output.push_str("::");
            output.push_str(
                &self
                    .names
                    .type_name(node.integer("consttype")?, node.integer("consttypmod")?)?,
            );
        }
        Ok(output)
    }
}

fn atom<'a>(node: &'a Node, name: &str) -> Result<&'a str, SQLError> {
    match node.field(name)? {
        Field::Atom(value) | Field::String(value) => Ok(value),
        _ => Err(invalid(format!("expected token in {name}"))),
    }
}

fn boolean_datum(bytes: &[u8]) -> Result<bool, SQLError> {
    match bytes.first() {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => Err(invalid("invalid boolean Datum")),
    }
}

fn parentheses(text: String, required: bool) -> String {
    if required {
        format!("({text})")
    } else {
        text
    }
}

fn sql_value(node: &Node) -> Result<String, SQLError> {
    let value = types::sql_value(node)?;
    let (_, modifier) = value.catalog();
    let name = value.name().to_ascii_uppercase();
    Ok(if modifier >= 0 {
        format!("{name}({modifier})")
    } else {
        name
    })
}
