//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain the selected aggregate, its coerced arguments and the query that owns the call.

use super::functions::Call;
use super::rows::{node_list, oid_list};
use super::{ColumnType, Encoder, Expr, Field, Node, RoutineIdentity, SQLError, TypedNode};
use crate::ast::NullsOrder;
use crate::catalog::aggregates::AggregateKind;
use crate::catalog::index::operator_classes::default_btree_operator_class;
use crate::catalog::node_tree::{invalid, select::native_discriminant, types::result_type};
use crate::catalog::type_metadata::{pg_type_collation_oid, pg_type_oid};
use crate::semantics::sets::AggregateReferences;
use pg_query::protobuf::{AggSplit, CoercionForm};

struct Target {
    value: TypedNode,
    reference: i64,
    junk: bool,
}

impl Target {
    fn new(value: TypedNode, junk: bool) -> Self {
        Self {
            value,
            junk,
            reference: 0,
        }
    }

    fn into_field(self, index: usize) -> Result<Field, SQLError> {
        let number = i64::try_from(index + 1).map_err(|_| invalid("aggregate target overflow"))?;
        Ok(Node::new(
            "TARGETENTRY",
            [
                ("expr", self.value.node.into()),
                ("resno", number.into()),
                ("resname", Field::Null),
                ("ressortgroupref", self.reference.into()),
                ("resorigtbl", 0.into()),
                ("resorigcol", 0.into()),
                ("resjunk", self.junk.into()),
            ],
        )
        .into())
    }
}

impl Encoder<'_> {
    pub(super) fn aggregate(
        &self,
        call: &Call<'_>,
        routine: RoutineIdentity,
        kind: AggregateKind,
        mut arguments: Vec<TypedNode>,
        variadic: bool,
    ) -> Result<TypedNode, SQLError> {
        let ordered_set = kind != AggregateKind::Normal;
        let aggregated = if ordered_set {
            let boundary = arguments
                .len()
                .checked_sub(call.order.len())
                .ok_or_else(|| invalid("missing ordered aggregate arguments"))?;
            arguments.split_off(boundary)
        } else {
            std::mem::take(&mut arguments)
        };
        let mut targets: Vec<_> = aggregated
            .into_iter()
            .map(|value| Target::new(value, false))
            .collect();
        let (order, distinct) = self.aggregate_order(call, ordered_set, &mut targets)?;
        let argument_types = arguments
            .iter()
            .chain(
                targets
                    .iter()
                    .filter(|target| !target.junk)
                    .map(|target| &target.value),
            )
            .map(|argument| result_type(&argument.node).map(i64::from))
            .collect::<Result<Vec<_>, _>>()?;
        let direct = node_list(
            arguments
                .into_iter()
                .map(|value| value.node.into())
                .collect(),
        );
        let args = node_list(
            targets
                .into_iter()
                .enumerate()
                .map(|(i, target)| target.into_field(i))
                .collect::<Result<_, _>>()?,
        );
        let filter = call
            .filter
            .map(|value| {
                self.encode(value, Some(&ColumnType::Boolean))
                    .map(|value| Field::from(value.node))
            })
            .transpose()?
            .unwrap_or(Field::Null);
        let depth = self.context.schema.query_depth();
        let owner = references([&args, &filter], depth)?.owner(depth)?;
        references([&direct], depth)?.validate_direct(owner)?;
        self.context.schema.record_aggregate(owner);
        let levels =
            i64::try_from(depth - owner).map_err(|_| invalid("aggregate query level overflow"))?;
        Ok(TypedNode {
            node: Node::new(
                "AGGREF",
                [
                    ("aggfnoid", routine.oid.into()),
                    ("aggtype", pg_type_oid(&routine.result_type).into()),
                    (
                        "aggcollid",
                        pg_type_collation_oid(&routine.result_type).into(),
                    ),
                    ("inputcollid", 0.into()),
                    ("aggtranstype", 0.into()),
                    ("aggargtypes", oid_list(argument_types)),
                    ("aggdirectargs", direct),
                    ("args", args),
                    ("aggorder", node_list(order)),
                    ("aggdistinct", node_list(distinct)),
                    ("aggfilter", filter),
                    ("aggstar", matches!(call.arguments, [Expr::Star]).into()),
                    ("aggvariadic", variadic.into()),
                    ("aggkind", Field::Atom(kind.code().into())),
                    ("aggpresorted", false.into()),
                    ("agglevelsup", levels.into()),
                    ("aggsplit", native_discriminant(AggSplit::AggsplitSimple)),
                    ("aggno", (-1).into()),
                    ("aggtransno", (-1).into()),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(routine.result_type),
        })
    }

    fn aggregate_order(
        &self,
        call: &Call<'_>,
        ordered_set: bool,
        targets: &mut Vec<Target>,
    ) -> Result<(Vec<Field>, Vec<Field>), SQLError> {
        let mut order = Vec::new();
        let mut next_reference = 1;
        for (position, key) in call.order.iter().enumerate() {
            let index = if ordered_set {
                position
            } else {
                let expression = self.encode(&key.expr, None)?;
                if let Some(index) = existing_target(targets, &expression.node)? {
                    index
                } else {
                    targets.push(Target::new(expression, true));
                    targets.len() - 1
                }
            };
            let target = &mut targets[index];
            if target.reference == 0 {
                order.push(sort_clause(
                    target,
                    next_reference,
                    key.descending,
                    key.nulls,
                )?);
                next_reference += 1;
            }
        }
        let mut distinct = Vec::new();
        if call.distinct {
            if targets.iter().any(|target| target.junk) {
                return Err(SQLError::Routine { sqlstate: "42P10".into(), message: "in an aggregate with DISTINCT, ORDER BY expressions must appear in argument list".into() });
            }
            distinct.clone_from(&order);
            for target in targets.iter_mut().filter(|target| target.reference == 0) {
                distinct.push(sort_clause(target, next_reference, false, None)?);
                next_reference += 1;
            }
        }
        Ok((order, distinct))
    }
}

fn existing_target(targets: &[Target], order: &Node) -> Result<Option<usize>, SQLError> {
    for (index, target) in targets.iter().enumerate() {
        let mut node = &target.value.node;
        while let Some(input) = super::super::types::implicit_argument(node)? {
            node = input.as_node()?;
        }
        if node == order {
            return Ok(Some(index));
        }
    }
    Ok(None)
}

fn sort_clause(
    target: &mut Target,
    reference: i64,
    descending: bool,
    nulls: Option<NullsOrder>,
) -> Result<Field, SQLError> {
    if target.value.ty.is_none() {
        let value = TypedNode {
            node: target.value.node.clone(),
            ty: None,
        };
        target.value = Encoder::coerce(value, &ColumnType::Text, CoercionForm::CoerceImplicitCast)?;
    }
    let ty = target.value.type_ref()?;
    let class = default_btree_operator_class(ty).ok_or_else(|| SQLError::Routine {
        sqlstate: "42883".into(),
        message: format!(
            "could not identify an ordering operator for type {}",
            ty.sql_name()
        ),
    })?;
    let sort = class
        .ordering_operator(descending)
        .ok_or_else(|| invalid("missing aggregate sort operator"))?;
    let equal = class
        .equality_operator(class.input_type_oid, class.input_type_oid)
        .and_then(crate::catalog::operators::builtin_operator)
        .ok_or_else(|| invalid("missing aggregate equality operator"))?;
    target.reference = reference;
    Ok(Node::new(
        "SORTGROUPCLAUSE",
        [
            ("tleSortGroupRef", reference.into()),
            ("eqop", i64::from(equal.oid).into()),
            ("sortop", i64::from(sort).into()),
            ("reverse_sort", descending.into()),
            (
                "nulls_first",
                nulls
                    .map_or(descending, |order| order == NullsOrder::First)
                    .into(),
            ),
            ("hashable", equal.can_hash.into()),
        ],
    )
    .into())
}

fn references<'a>(
    fields: impl IntoIterator<Item = &'a Field>,
    depth: usize,
) -> Result<AggregateReferences, SQLError> {
    let mut found = AggregateReferences::default();
    for field in fields {
        field.visit_query_nodes(0, &mut |node, nested| {
            let (name, nearest) = match node.kind.as_str() {
                "VAR" => ("varlevelsup", &mut found.variable),
                "AGGREF" => ("agglevelsup", &mut found.aggregate),
                _ => return Ok(true),
            };
            let levels =
                usize::try_from(node.integer(name)?).map_err(|_| invalid("invalid query level"))?;
            if let Some(relative) = levels.checked_sub(nested) {
                let owner = depth
                    .checked_sub(relative)
                    .ok_or_else(|| invalid("reference outside stored expression"))?;
                *nearest = (*nearest).max(Some(owner));
            }
            Ok(false)
        })?;
    }
    Ok(found)
}
