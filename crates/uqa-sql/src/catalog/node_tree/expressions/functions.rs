//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep a routine's declared identity separate from its supplied call arguments.

use super::{
    ColumnType, Encoder, Expr, Field, FunctionBinding, Node, RoutineIdentity, SQLError, TypedNode,
};
use crate::ast::{
    FunctionCallSyntax, FunctionDispatch, RoutineInvocationBinding, RoutineVariadicMode,
};
use crate::binding::ordered_calls::{self, DirectArguments, Kind, Modifiers};
use crate::catalog::type_metadata::{pg_type_collation_oid, pg_type_oid};
use crate::expr::{call_argument_name, call_argument_value, variadic_argument_value};
use crate::type_resolution::RoutineCallDescriptor;
use pg_query::protobuf::CoercionForm;

pub(super) struct Call<'a> {
    pub name: &'a str,
    pub binding: Option<&'a FunctionBinding>,
    pub arguments: &'a [Expr],
    pub distinct: bool,
    pub order: &'a [crate::ast::OrderBy],
    pub syntax: FunctionCallSyntax,
    pub filter: Option<&'a Expr>,
}

impl Call<'_> {
    fn validate(
        &self,
        routine: &RoutineIdentity,
        direct: DirectArguments,
        within_group: bool,
        names: &[Option<String>],
        types: &[Option<ColumnType>],
    ) -> Result<(), SQLError> {
        let kind = if let Some(signature) = routine.aggregate {
            if signature.kind == crate::catalog::aggregates::AggregateKind::Normal {
                ordered_calls::validate_parameterless(self.name, direct)?;
            }
            Kind::from_aggregate(
                signature,
                routine
                    .invocation
                    .parameter_types
                    .last()
                    .map(String::as_str),
            )
        } else {
            Kind::Ordinary
        };
        ordered_calls::validate(
            self.name,
            kind,
            Modifiers {
                direct,
                within_group,
                ordered: self.order.len(),
                distinct: self.distinct,
                filtered: self.filter.is_some(),
            },
            names,
            types,
        )
    }
}

impl RoutineIdentity {
    /// A fixed positional signature with no defaults or variadic expansion.
    #[must_use]
    pub fn positional(oid: i64, argument_types: Vec<ColumnType>, result_type: ColumnType) -> Self {
        let names = argument_types
            .iter()
            .map(ColumnType::catalog_name)
            .collect::<Vec<_>>();
        Self {
            oid,
            returns_set: false,
            aggregate: None,
            invocation: RoutineInvocationBinding {
                argument_positions: (0..names.len()).collect(),
                argument_targets: names.clone(),
                argument_sources: Vec::new(),
                parameter_types: names,
                return_type: Some(result_type.catalog_name()),
                variadic_mode: RoutineVariadicMode::None,
            },
            result_type,
        }
    }
}

impl Encoder<'_> {
    pub(super) fn function(
        &self,
        expression: &Expr,
        call: Call<'_>,
    ) -> Result<TypedNode, SQLError> {
        let Call {
            name,
            binding,
            arguments: written,
            syntax,
            ..
        } = call;
        if !call.distinct && call.order.is_empty() && call.filter.is_none() {
            if let Some(value) = self.construct(expression, name, binding, written)? {
                return Ok(value);
            }
        }
        let star = matches!(written, [Expr::Star]);
        let direct = if star { &[][..] } else { written };
        let within_group = crate::binding::ordered_calls::uses_ordered_arguments(
            syntax,
            name,
            binding,
            call.order.len(),
        );
        let mut arguments: Vec<_> = direct.iter().collect();
        if within_group {
            arguments.extend(call.order.iter().map(|key| &key.expr));
        }
        let types = arguments
            .iter()
            .map(|arg| self.expression_type(call_argument_value(arg)))
            .collect::<Result<Vec<_>, _>>()?;
        let names = arguments
            .iter()
            .map(|arg| call_argument_name(arg).map(|name| name.map(str::to_owned)))
            .collect::<Result<Vec<_>, _>>()?;
        let helper = if let Some(dispatch @ FunctionDispatch::PatternEscape { similar }) =
            binding.and_then(|binding| binding.dispatch)
        {
            if !(1..=2).contains(&types.len()) {
                return Err(SQLError::Internal("invalid pattern escape operands".into()));
            }
            let inputs = [
                types.first().and_then(Option::as_ref),
                types.get(1).and_then(Option::as_ref),
            ];
            let ty = crate::type_resolution::pattern::select_escape(
                similar,
                &inputs[..types.len()],
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )?;
            let mut selected = FunctionBinding::dispatched(dispatch);
            selected.argument_types = vec![ty.sql_name(); types.len()];
            Some(selected)
        } else {
            None
        };
        // Operator syntax retains its token on the expression. Its binding
        // identifies the procedure whose signature coerces the operands.
        let operator = binding.filter(|binding| binding.operator_oid().is_some());
        let name = helper
            .as_ref()
            .or(operator)
            .map_or(name, |binding| binding.name.as_ref());
        let routine = self.context.routines.resolve(
            name,
            helper.as_ref().or(binding),
            RoutineCallDescriptor {
                argument_names: &names,
                argument_types: &types,
                explicit_variadic: arguments
                    .last()
                    .is_some_and(|arg| variadic_argument_value(arg).is_some()),
            },
        )?;
        call.validate(
            &routine,
            if star {
                DirectArguments::Star
            } else {
                DirectArguments::Values(direct.len())
            },
            within_group,
            &names,
            &types,
        )?;
        let (arguments, variadic) =
            self.routine_arguments(&arguments, &names, &routine.invocation)?;
        if let Some(oid) = operator.and_then(FunctionBinding::operator_oid) {
            return Ok(super::operator_node(
                i64::from(oid.get()),
                routine.oid,
                arguments,
                routine.result_type,
            ));
        }
        if let Some(signature) = routine.aggregate {
            return self.aggregate(&call, routine, signature.kind, arguments, variadic);
        }
        Ok(self.scalar_routine(routine, arguments, variadic, syntax))
    }

    fn scalar_routine(
        &self,
        routine: RoutineIdentity,
        arguments: Vec<TypedNode>,
        variadic: bool,
        syntax: FunctionCallSyntax,
    ) -> TypedNode {
        if routine.returns_set {
            self.has_set_calls.set(true);
        }
        CallNode {
            oid: routine.oid,
            result: routine.result_type,
            returns_set: routine.returns_set,
            variadic,
            format: if syntax.is_sql_syntax() {
                CoercionForm::CoerceSqlSyntax
            } else {
                CoercionForm::CoerceExplicitCall
            },
            input_collation: 0,
        }
        .encode(
            arguments
                .into_iter()
                .map(|argument| argument.node.into())
                .collect(),
        )
    }

    fn routine_arguments(
        &self,
        arguments: &[&Expr],
        names: &[Option<String>],
        invocation: &RoutineInvocationBinding,
    ) -> Result<(Vec<TypedNode>, bool), SQLError> {
        if invocation.argument_targets.len() != arguments.len()
            || invocation.argument_positions.len() != arguments.len()
        {
            return Err(SQLError::Internal(
                "catalog invocation differs from supplied arguments".into(),
            ));
        }
        let packed = match invocation.variadic_mode {
            RoutineVariadicMode::Expanded { parameter_index }
                if invocation
                    .parameter_types
                    .get(parameter_index)
                    .is_some_and(|ty| ty != "any") =>
            {
                Some(parameter_index)
            }
            _ => None,
        };
        let mut fields = Vec::with_capacity(arguments.len());
        let mut elements = Vec::new();
        for (index, argument) in arguments.iter().enumerate() {
            let position = invocation.argument_positions[index];
            if position >= invocation.parameter_types.len() {
                return Err(SQLError::Internal(
                    "invalid catalog invocation parameter".into(),
                ));
            }
            let value = call_argument_value(argument);
            let target = &invocation.argument_targets[index];
            let mut argument = if target == "unknown" {
                let Expr::Literal(value) = value else {
                    return Err(SQLError::Internal(
                        "unknown routine argument is not a literal".into(),
                    ));
                };
                TypedNode {
                    node: super::values::unknown_constant(value)?,
                    ty: None,
                }
            } else {
                self.encode(value, Some(&self.resolve_type(target)?))?
            };
            if packed == Some(position) {
                if names[index].is_some() {
                    return Err(SQLError::Internal(
                        "expanded variadic argument has a name".into(),
                    ));
                }
                elements.push(argument.node.into());
            } else {
                if let Some(name) = &names[index] {
                    argument.node = named_argument(argument.node, name, position)?;
                }
                fields.push(argument);
            }
        }
        if let Some(position) = packed {
            let ty = self.resolve_type(&invocation.parameter_types[position])?;
            fields.push(TypedNode {
                node: variadic_array(&ty, elements)?,
                ty: Some(ty),
            });
        }
        Ok((
            fields,
            packed.is_some()
                || matches!(
                    invocation.variadic_mode,
                    RoutineVariadicMode::Explicit { .. }
                ),
        ))
    }
}

fn named_argument(node: Node, name: &str, position: usize) -> Result<Node, SQLError> {
    let position = i64::try_from(position)
        .map_err(|_| super::super::invalid("routine argument position exceeds catalog integer"))?;
    Ok(Node::new(
        "NAMEDARGEXPR",
        [
            ("arg", node.into()),
            ("name", Field::Atom(name.into())),
            ("argnumber", position.into()),
            ("location", (-1).into()),
        ],
    ))
}

fn variadic_array(ty: &ColumnType, elements: Vec<Field>) -> Result<Node, SQLError> {
    let ColumnType::Array(element) = ty else {
        return Err(SQLError::Internal(
            "expanded routine parameter is not an array".into(),
        ));
    };
    Ok(Node::new(
        "ARRAYEXPR",
        [
            ("array_typeid", pg_type_oid(ty).into()),
            ("array_collid", pg_type_collation_oid(ty).into()),
            ("element_typeid", pg_type_oid(element).into()),
            ("elements", Field::List(elements)),
            ("multidims", false.into()),
            ("list_start", (-1).into()),
            ("list_end", (-1).into()),
            ("location", (-1).into()),
        ],
    ))
}

/// The resolved signature and the coercion form belong to the stored
/// expression. Casts and catalog-generated calls use the same node layout.
pub(super) struct CallNode {
    pub oid: i64,
    pub result: ColumnType,
    pub returns_set: bool,
    pub variadic: bool,
    pub format: CoercionForm,
    pub input_collation: i64,
}

impl CallNode {
    pub(super) fn encode(self, arguments: Vec<Field>) -> TypedNode {
        TypedNode {
            node: Node::new(
                "FUNCEXPR",
                [
                    ("funcid", self.oid.into()),
                    ("funcresulttype", pg_type_oid(&self.result).into()),
                    ("funcretset", self.returns_set.into()),
                    ("funcvariadic", self.variadic.into()),
                    ("funcformat", self.format.into()),
                    ("funccollid", pg_type_collation_oid(&self.result).into()),
                    ("inputcollid", self.input_collation.into()),
                    ("args", super::rows::node_list(arguments)),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(self.result),
        }
    }
}
