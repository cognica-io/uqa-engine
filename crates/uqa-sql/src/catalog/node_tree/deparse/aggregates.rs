//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reconstruct aggregate syntax from its selected routine and analyzed target entries.

use super::{atom, invalid, list, parentheses, types, Field, Node, Renderer, SQLError};
use crate::catalog::aggregates::AggregateKind;
use crate::catalog::index::operator_classes::default_btree_operator_class;
use crate::catalog::type_metadata::{builtin_array_element, builtin_scalar_type};
use crate::ColumnType;

impl Renderer<'_> {
    pub(super) fn aggregate(&self, aggregate: &Node) -> Result<String, SQLError> {
        let kind = AggregateKind::read(atom(aggregate, "aggkind")?)
            .ok_or_else(|| invalid("unknown aggregate kind"))?;
        let ordered_set = kind != AggregateKind::Normal;
        let targets = list(aggregate, "args")?
            .iter()
            .map(|field| match field {
                Field::Node(target) if target.kind == "TARGETENTRY" => Ok(target),
                _ => Err(invalid("expected an aggregate target entry")),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let direct = list(aggregate, "aggdirectargs")?;
        let order = list(aggregate, "aggorder")?;
        let star = aggregate.boolean("aggstar")?;
        let variadic = aggregate.boolean("aggvariadic")?;
        let arguments = if ordered_set {
            if star || variadic || order.is_empty() {
                return Err(invalid("invalid ordered-set aggregate operands"));
            }
            direct
                .iter()
                .map(|arg| self.field(arg, self.pretty))
                .collect::<Result<Vec<_>, _>>()?
                .join(", ")
        } else {
            if !direct.is_empty() || (star && (!targets.is_empty() || variadic)) {
                return Err(invalid("invalid aggregate operands"));
            }
            if star {
                "*".into()
            } else {
                let mut arguments = Vec::new();
                for target in &targets {
                    if !target.boolean("resjunk")? {
                        arguments.push(self.field(target.field("expr")?, self.pretty)?);
                    }
                }
                Self::variadic_argument(&mut arguments, variadic)?;
                arguments.join(", ")
            }
        };
        let sort = order
            .iter()
            .map(|clause| self.aggregate_order(clause, &targets))
            .collect::<Result<Vec<_>, _>>()?
            .join(", ");
        let filter = match aggregate.field("aggfilter")? {
            Field::Null => None,
            value => Some(self.field(super::coercions::implicit_cast_input(value)?, self.pretty)?),
        };
        Ok(crate::render::function_syntax::call_sql(
            &self.routine_name(aggregate.integer("aggfnoid")?)?,
            arguments,
            !list(aggregate, "aggdistinct")?.is_empty(),
            (!order.is_empty()).then_some(sort.as_str()),
            ordered_set,
            filter.as_deref(),
        ))
    }

    fn aggregate_order(&self, field: &Field, targets: &[&Node]) -> Result<String, SQLError> {
        let Field::Node(clause) = field else {
            return Err(invalid("expected a stored sort clause"));
        };
        if clause.kind != "SORTGROUPCLAUSE" {
            return Err(invalid("expected a stored sort clause"));
        }
        let reference = clause.integer("tleSortGroupRef")?;
        if reference <= 0 {
            return Err(invalid("invalid aggregate sort reference"));
        }
        let mut expression = None;
        for target in targets {
            if target.integer("ressortgroupref")? == reference {
                let Field::Node(arg) = target.field("expr")? else {
                    return Err(invalid("invalid aggregate sort target"));
                };
                if expression.replace(arg).is_some() {
                    return Err(invalid("duplicate aggregate sort reference"));
                }
            }
        }
        let expression = expression.ok_or_else(|| invalid("missing aggregate sort target"))?;
        let mut text = match expression.kind.as_str() {
            "CONST" => format!(
                "{}::{}",
                self.constant_labeled(expression, false)?,
                self.names.type_name(
                    expression.integer("consttype")?,
                    expression.integer("consttypmod")?
                )?
            ),
            "VAR" => self.variable(expression)?.0,
            _ => parentheses(
                self.node(expression, self.pretty)?,
                self.pretty
                    || matches!(
                        expression.kind.as_str(),
                        "FUNCEXPR" | "AGGREF" | "WINDOWFUNC" | "JSONCONSTRUCTOREXPR"
                    ),
            ),
        };
        let type_oid = types::result_type(expression)?;
        let ty = if let Some(ty) = builtin_scalar_type(type_oid) {
            ty.clone()
        } else if let Some(element) = builtin_array_element(type_oid) {
            ColumnType::Array(Box::new(element.clone()))
        } else {
            self.names
                .value_catalog()
                .ok_or_else(|| invalid("catalog sort type metadata is unavailable"))?
                .value_type_by_oid(type_oid)?
                .ok_or_else(|| invalid("unknown catalog sort type"))?
        };
        let class = default_btree_operator_class(&ty);
        let operator = u32::try_from(clause.integer("sortop")?)
            .map_err(|_| invalid("invalid sort operator OID"))?;
        let nulls_first = clause.boolean("nulls_first")?;
        let nulls = if class.and_then(|class| class.ordering_operator(false)) == Some(operator) {
            nulls_first.then_some(" NULLS FIRST")
        } else if class.and_then(|class| class.ordering_operator(true)) == Some(operator) {
            text.push_str(" DESC");
            (!nulls_first).then_some(" NULLS LAST")
        } else {
            let op = crate::catalog::operators::builtin_operator(operator)
                .ok_or_else(|| invalid("unknown catalog sort operator"))?;
            text.push_str(" USING ");
            text.push_str(op.name);
            Some(if nulls_first {
                " NULLS FIRST"
            } else {
                " NULLS LAST"
            })
        };
        if let Some(nulls) = nulls {
            text.push_str(nulls);
        }
        Ok(text)
    }
}
