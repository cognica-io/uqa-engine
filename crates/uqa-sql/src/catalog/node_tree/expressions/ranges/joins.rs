//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Build join nodes from the bound output layout, preserving outer-join ownership and physical input numbers.

use super::super::rows::{node_list, number_list};
use super::{
    alias_node, native_discriminant, ordinal, Address, FromItem, Origin, Qualifier, Range,
    RangeScope,
};
use crate::ast::{BinaryOp, Expr, JoinKind, JoinUsing};
use crate::catalog::node_tree::expressions::{
    boolean_node, collations, Encoder, ExpressionContext, TypedNode,
};
use crate::catalog::node_tree::{invalid, Field, Node};
use crate::schema::join_output::JoinOutputSource;
use crate::semantics::{
    alias_join_schema, join_using_layout, resolve_join_using, resolve_join_using_with_resolver,
    ResolvedJoinUsing,
};
use crate::{ColumnType, RowSchema, SQLError};
use pg_query::protobuf::{CoercionForm, RteKind};
use uqa_core::memory::ProductionControl;

pub(super) struct Declaration<'a> {
    pub(super) kind: JoinKind,
    pub(super) on: Option<Condition<'a>>,
    pub(super) using: Option<&'a JoinUsing>,
    pub(super) natural: bool,
    pub(super) alias: Option<&'a str>,
    pub(super) column_aliases: &'a [String],
}

pub(super) enum Condition<'a> {
    Expression(&'a Expr),
    /// The lowered expression is used solely to infer a scalar subquery's output type.
    Lowered,
}

impl<'a> From<&'a Expr> for Condition<'a> {
    fn from(value: &'a Expr) -> Self {
        Self::Expression(value)
    }
}

impl From<&crate::ScalarExpr> for Condition<'_> {
    fn from(_: &crate::ScalarExpr) -> Self {
        Self::Lowered
    }
}

impl Range {
    fn output_number(&self, pos: usize) -> Result<i64, SQLError> {
        match self.origin {
            Origin::Relation { .. } => Ok(self.addresses[pos].number),
            Origin::Join { .. } => ordinal(pos),
        }
    }
}

impl RangeScope<'_> {
    pub(super) fn join(
        &mut self,
        inputs: [FromItem; 2],
        declaration: Declaration<'_>,
        encoder: &Encoder<'_>,
    ) -> Result<FromItem, SQLError> {
        let [left, right] = &inputs;
        let children = [left.index, right.index];
        let left_schema = &self.ranges[left.index].public;
        let right_schema = &self.ranges[right.index].public;
        let using = if let Some(resolver) = encoder.context.types {
            resolve_join_using_with_resolver(
                declaration.using,
                declaration.natural,
                left_schema,
                right_schema,
                resolver,
                &ProductionControl::uncontrolled(),
            )?
            .map(|using| using.into_uncontrolled().expect("join node operands"))
        } else {
            resolve_join_using(
                declaration.using,
                declaration.natural,
                left_schema,
                right_schema,
            )?
        };
        let (output, fields) =
            join_layout(declaration.kind, left_schema, right_schema, using.as_ref())?;
        let public = alias_join_schema(&output, declaration.alias, declaration.column_aliases)?;

        self.expose(&inputs);
        let qualification =
            self.join_qualification(declaration.on.as_ref(), using.as_ref(), &inputs, encoder)?;
        let index = self.ranges.len();
        let number = ordinal(index)?;
        let (left_nullable, right_nullable) = declaration.kind.input_nullability(false);
        for (child, nullable) in [(left, left_nullable), (right, right_nullable)] {
            if nullable {
                for range in &mut self.ranges[child.first..=child.index] {
                    range.nulling.push(number);
                }
            }
        }

        let (values, addresses) =
            self.alias_variables(children, fields, declaration.alias.is_some())?;
        let columns = self.input_numbers(children, using.as_ref(), declaration.kind)?;
        let nodes = JoinNodes::new(&declaration, using.as_ref());
        let entry = nodes.range_entry(&public, columns, values)?;
        let first = left.first;
        let [left, right] = inputs;
        let qualifiers = if let Some(name) = declaration.alias {
            vec![Qualifier {
                name: name.to_owned(),
                range: index,
                using_columns: None,
            }]
        } else {
            let mut names = left.qualifiers;
            names.extend(right.qualifiers);
            if let Some(name) = nodes.using_name {
                names.push(Qualifier {
                    name: name.to_owned(),
                    range: index,
                    using_columns: Some(nodes.using_columns.len()),
                });
            }
            names
        };
        self.ranges.push(Range {
            lookup: public.clone(),
            public,
            row_type: ColumnType::Record,
            addresses,
            origin: Origin::Join { children },
            nulling: Vec::new(),
            entry,
        });
        Ok(FromItem {
            index,
            first,
            qualifiers,
            tree: nodes.join_tree(left.tree, right.tree, qualification, number),
        })
    }

    fn alias_variables(
        &self,
        children: [usize; 2],
        fields: Vec<JoinOutputSource>,
        named: bool,
    ) -> Result<(Vec<Field>, Vec<Address>), SQLError> {
        let [left, right] = children;
        let width = self.ranges[left].public.len();
        let positions = |slot| {
            if slot < width {
                (left, slot)
            } else {
                (right, slot - width)
            }
        };
        let mut values = Vec::with_capacity(fields.len());
        let mut addresses = Vec::with_capacity(fields.len());
        let index = self.ranges.len();
        let number = ordinal(index)?;
        for (position, source) in fields.into_iter().enumerate() {
            let output_address = Address::new(index, ordinal(position)?);
            let (mut value, mut address) = match source {
                JoinOutputSource::Input(slot) => {
                    let (input, pos) = positions(slot);
                    (
                        self.input_var(input, pos, false)?,
                        self.ranges[input].addresses[pos],
                    )
                }
                JoinOutputSource::Cast { input, ty } => {
                    let (child, pos) = positions(input);
                    (
                        join_coerce(self.input_var(child, pos, false)?, &ty)?,
                        output_address,
                    )
                }
                JoinOutputSource::Coalesce { left, right, ty } => {
                    let mut arguments = Vec::with_capacity(2);
                    for slot in [left, right] {
                        let (child, pos) = positions(slot);
                        arguments.push(
                            join_coerce(self.input_var(child, pos, false)?, &ty)?
                                .node
                                .into(),
                        );
                    }
                    (TypedNode::coalesce(ty, arguments), output_address)
                }
            };
            collations::assign(&mut value.node)?;
            values.push(value.node.into());
            if named {
                address.syntax = Some((number, output_address.number));
            }
            addresses.push(address);
        }
        Ok((values, addresses))
    }

    fn input_numbers(
        &self,
        children: [usize; 2],
        using: Option<&ResolvedJoinUsing>,
        kind: JoinKind,
    ) -> Result<[Vec<i64>; 2], SQLError> {
        let inputs = children.map(|index| &self.ranges[index]);
        let widths = inputs.map(|range| range.public.len());
        let mut numbers = widths.map(Vec::with_capacity);
        if let Some(using) = using {
            using.visit_output_inputs(kind, widths[0], widths[1], |origins| {
                for (side, position) in origins.into_iter().enumerate() {
                    if let Some(position) = position {
                        numbers[side].push(inputs[side].output_number(position)?);
                    }
                }
                Ok(())
            })?;
        } else {
            for (range, numbers) in inputs.into_iter().zip(&mut numbers) {
                for position in 0..range.public.len() {
                    numbers.push(range.output_number(position)?);
                }
            }
        }
        Ok(numbers)
    }

    fn join_qualification(
        &mut self,
        condition: Option<&Condition<'_>>,
        using: Option<&ResolvedJoinUsing>,
        inputs: &[FromItem; 2],
        encoder: &Encoder<'_>,
    ) -> Result<Option<Field>, SQLError> {
        let mut value = match condition {
            Some(Condition::Lowered) => return Ok(None),
            Some(Condition::Expression(expr)) => {
                let context = ExpressionContext {
                    schema: self,
                    ..*encoder.context
                };
                let child = Encoder {
                    relations: encoder.relations,
                    ..context.encoder()
                };
                let value = child.encode(expr, Some(&ColumnType::Boolean))?;
                let nested = child.has_sublinks.get();
                self.has_join_sublinks |= nested;
                value
            }
            None => {
                let mut predicates = Vec::new();
                if let Some(using) = using {
                    for (l, r, selected) in using.comparison_inputs() {
                        let left = self.input_var(inputs[0].index, l, true)?;
                        let right = self.input_var(inputs[1].index, r, true)?;
                        let predicate = if let Some((binding, operands)) = selected {
                            let [left_type, right_type] = operands else {
                                return Err(SQLError::Internal(
                                    "invalid USING operator signature".into(),
                                ));
                            };
                            let oid = binding.operator_oid().expect("selected USING operator");
                            let procedure = encoder
                                .context
                                .types
                                .and_then(|resolver| resolver.enum_labels())
                                .and_then(|catalog| catalog.value_operator(oid.get()))
                                .and_then(|row| row.implementation)
                                .ok_or_else(|| {
                                    SQLError::Internal(format!(
                                        "cache lookup failed for operator {oid}"
                                    ))
                                })?;
                            crate::catalog::node_tree::expressions::operator_node(
                                i64::from(oid.get()),
                                i64::from(procedure.function.get()),
                                [
                                    join_coerce(left, left_type)?,
                                    join_coerce(right, right_type)?,
                                ],
                                ColumnType::Boolean,
                            )
                        } else {
                            Encoder::typed_binary(BinaryOp::Equal, left, right)?
                        };
                        predicates.push(predicate.node.into());
                    }
                }
                match predicates.len() {
                    0 => return Ok(Some(Field::Null)),
                    1 => {
                        let mut predicate = predicates.pop().expect("one join predicate");
                        if let Field::Node(node) = &mut predicate {
                            collations::assign(node)?;
                        }
                        return Ok(Some(predicate));
                    }
                    _ => boolean_node("and", predicates),
                }
            }
        };
        collations::assign(&mut value.node)?;
        Ok(Some(value.node.into()))
    }
}

fn join_coerce(value: TypedNode, ty: &ColumnType) -> Result<TypedNode, SQLError> {
    Encoder::coerce(value, ty, CoercionForm::CoerceImplicitCast)
}

fn join_layout(
    kind: JoinKind,
    left: &RowSchema,
    right: &RowSchema,
    using: Option<&ResolvedJoinUsing>,
) -> Result<(RowSchema, Vec<JoinOutputSource>), SQLError> {
    let joined = RowSchema::join(left, right, []);
    if let Some(using) = using {
        let (columns, aliases) = join_using_layout(kind, left, right, using)?;
        let (schema, _) = crate::schema::join_output::compile_layout_with_control(
            &joined,
            &columns,
            &aliases,
            &ProductionControl::uncontrolled(),
        )?;
        Ok((
            schema,
            columns.into_iter().map(|(_, _, source)| source).collect(),
        ))
    } else {
        let fields = (0..joined.len()).map(JoinOutputSource::Input).collect();
        Ok((joined, fields))
    }
}

/// Both the range table and the join tree carry the same resolved type and aliases.
struct JoinNodes<'a> {
    kind: Field,
    natural: bool,
    name: &'a str,
    alias: Field,
    using_name: Option<&'a str>,
    using_columns: Vec<String>,
    using_alias: Field,
}

impl<'a> JoinNodes<'a> {
    fn new(declaration: &Declaration<'a>, using: Option<&ResolvedJoinUsing>) -> Self {
        let using_columns: Vec<_> = using
            .iter()
            .flat_map(|clause| clause.inputs().map(|(name, _, _)| name.to_owned()))
            .collect();
        let using_name = declaration.using.and_then(|clause| clause.alias.as_deref());
        let using_alias =
            using_name.map_or(Field::Null, |name| alias_node(name, using_columns.clone()));
        Self {
            kind: native_discriminant(declaration.kind.node_type()),
            natural: declaration.natural,
            name: JoinKind::range_name(declaration.alias),
            alias: declaration.alias.map_or(Field::Null, |name| {
                alias_node(name, declaration.column_aliases.to_vec())
            }),
            using_name,
            using_columns,
            using_alias,
        }
    }

    fn range_entry(
        &self,
        public: &RowSchema,
        [left, right]: [Vec<i64>; 2],
        values: Vec<Field>,
    ) -> Result<Node, SQLError> {
        let exposed = (0..public.len())
            .map(|p| {
                public
                    .public_name(p)
                    .unwrap_or(&public.columns()[p])
                    .to_owned()
            })
            .collect();
        let merged = i64::try_from(self.using_columns.len())
            .map_err(|_| invalid("merged column count overflow"))?;
        Ok(Node::new(
            "RANGETBLENTRY",
            [
                ("alias", self.alias.clone()),
                ("eref", alias_node(self.name, exposed)),
                ("rtekind", native_discriminant(RteKind::RteJoin)),
                ("jointype", self.kind.clone()),
                ("joinmergedcols", merged.into()),
                ("joinaliasvars", node_list(values)),
                ("joinleftcols", number_list("i", left)),
                ("joinrightcols", number_list("i", right)),
                ("join_using_alias", self.using_alias.clone()),
                ("lateral", false.into()),
                ("inFromCl", true.into()),
                ("securityQuals", Field::Null),
            ],
        ))
    }

    fn join_tree(
        self,
        left: Option<Node>,
        right: Option<Node>,
        qualification: Option<Field>,
        number: i64,
    ) -> Option<Node> {
        Some(Node::new(
            "JOINEXPR",
            [
                ("jointype", self.kind),
                ("isNatural", self.natural.into()),
                ("larg", left?.into()),
                ("rarg", right?.into()),
                (
                    "usingClause",
                    node_list(
                        self.using_columns
                            .into_iter()
                            .map(Field::StringValue)
                            .collect(),
                    ),
                ),
                ("join_using_alias", self.using_alias),
                ("quals", qualification?),
                ("alias", self.alias),
                ("rtindex", number.into()),
            ],
        ))
    }
}
