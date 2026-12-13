//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordinary WITHIN GROUP lookup keeps declared signatures and modifier checks separate from input coercion.

mod production;
pub(super) use production::resolve_with_control;

use crate::ast::{ColumnType, FunctionBinding, FunctionOrderSyntax};
use crate::type_resolution::ResolvedFunctionOverload;
use crate::{FunctionTypeResolver, SQLError};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Ordinary,
    Aggregate,
    OrderedSet { direct: usize, polymorphic: bool },
    Hypothetical,
    Window,
}

impl Kind {
    /// Only an unbound call can select a registration in the invoking runtime.
    pub(super) fn callback(
        routines: &dyn crate::routines::RoutineResolution,
        name: &str,
        binding: Option<&FunctionBinding>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<Self>, SQLError> {
        if binding.is_some() || !routines.has_untyped_function_with_control(name, control)? {
            return Ok(None);
        }
        Ok(Some(
            if routines.has_registered_aggregate_function_with_control(name, control)? {
                Self::Aggregate
            } else {
                Self::Ordinary
            },
        ))
    }

    pub(crate) fn from_aggregate(
        signature: crate::catalog::aggregates::AggregateSignature,
        ordered_type: Option<&str>,
    ) -> Self {
        use crate::catalog::aggregates::AggregateKind;
        match signature.kind {
            AggregateKind::Normal => Self::Aggregate,
            AggregateKind::OrderedSet => Self::OrderedSet {
                direct: signature.direct_arguments,
                polymorphic: ordered_type.is_some_and(is_polymorphic),
            },
            AggregateKind::Hypothetical => Self::Hypothetical,
        }
    }
}

pub(crate) fn uses_ordered_arguments(
    syntax: FunctionOrderSyntax,
    name: &str,
    binding: Option<&FunctionBinding>,
    ordered: usize,
) -> bool {
    syntax == FunctionOrderSyntax::WithinGroup
        || (syntax == FunctionOrderSyntax::Legacy && ordered > 0 && is_ordered_set(name, binding))
}

pub(super) fn is_ordered_set(name: &str, binding: Option<&FunctionBinding>) -> bool {
    use crate::catalog::aggregates::AggregateOperation;
    AggregateOperation::resolve(name, binding).is_some_and(AggregateOperation::is_ordered_set)
}

/// Resolve declared signatures together with SQL catalog routines. Ordered inputs
/// are already in `types`; they remain separate in the actual expression tree.
pub(super) fn resolve(
    name: &str,
    binding: Option<&FunctionBinding>,
    names: &[Option<String>],
    types: &[Option<ColumnType>],
    variadic: bool,
    resolver: &dyn FunctionTypeResolver,
) -> Result<Option<(ResolvedFunctionOverload, Kind)>, SQLError> {
    Ok(resolve_with_control(
        name,
        binding,
        names,
        types,
        variadic,
        resolver,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    .map(|(selected, kind)| {
        (
            selected
                .into_uncontrolled()
                .expect("ordinary ordered call selection"),
            kind,
        )
    }))
}

pub(super) fn is_polymorphic(name: &str) -> bool {
    name == crate::ast::ExpressionPseudoType::Any.name()
        || crate::type_resolution::polymorphic_type_from_canonical(name).is_some()
}

#[derive(Clone, Copy)]
pub(crate) enum DirectArguments {
    Values(usize),
    Star,
}

impl From<&[crate::ScalarExpr]> for DirectArguments {
    fn from(arguments: &[crate::ScalarExpr]) -> Self {
        if matches!(arguments, [crate::ScalarExpr::Star]) {
            Self::Star
        } else {
            Self::Values(arguments.len())
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Modifiers {
    pub direct: DirectArguments,
    pub ordered: usize,
    pub within_group: bool,
    pub distinct: bool,
    pub filtered: bool,
}

pub(crate) fn validate(
    name: &str,
    kind: Kind,
    modifiers: Modifiers,
    names: &[Option<String>],
    types: &[Option<ColumnType>],
) -> Result<(), SQLError> {
    let Modifiers {
        direct,
        ordered,
        within_group,
        distinct,
        filtered,
    } = modifiers;
    let bare_star = matches!(direct, DirectArguments::Star);
    let direct = match direct {
        DirectArguments::Values(count) => count,
        DirectArguments::Star => 0,
    };
    let wrong = |message| SQLError::Routine {
        sqlstate: "42809".into(),
        message,
    };
    match kind {
        Kind::Ordinary => {
            if bare_star {
                return Err(wrong(format!("{name}(*) specified, but {name} is not an aggregate function")));
            }
            let modifier = if distinct { Some("DISTINCT") }
            else if within_group { Some("WITHIN GROUP") }
            else if ordered > 0 { Some("ORDER BY") }
            else if filtered { Some("FILTER") } else { None };
            if let Some(modifier) = modifier {
                return Err(wrong(format!("{modifier} specified, but {name} is not an aggregate function")));
            }
        }
        Kind::Aggregate if within_group => return Err(wrong(format!(
            "{name} is not an ordered-set aggregate, so it cannot have WITHIN GROUP"
        ))),
        Kind::OrderedSet { .. } | Kind::Hypothetical if !within_group => return Err(wrong(format!(
            "WITHIN GROUP is required for ordered-set aggregate {name}"
        ))),
        Kind::OrderedSet { direct: expected, .. } if direct != expected => return Err(invalid_split(name, names, types, format!(
            "There is an ordered-set aggregate {name}, but it requires {expected} direct argument{}, not {direct}.", if expected == 1 { "" } else { "s" }
        ))),
        Kind::Hypothetical if direct != ordered => return Err(invalid_split(name, names, types, format!(
            "To use the hypothetical-set aggregate {name}, the number of hypothetical direct arguments (here {direct}) must match the number of ordering columns (here {ordered})."
        ))),
        Kind::Window => return Err(wrong(format!("window function {name} requires an OVER clause"))),
        _ => {},
    }
    // ParseFuncOrColumn checks the selected routine's modifiers before
    // enforce_generic_type_consistency, and reads implicit inputs afterwards.
    if matches!(
        kind,
        Kind::OrderedSet {
            polymorphic: true,
            ..
        }
    ) && types.last().is_some_and(Option::is_none)
    {
        return Err(SQLError::Routine {
            sqlstate: "42804".into(),
            message: "could not determine polymorphic type because input has type unknown".into(),
        });
    }
    Ok(())
}

fn invalid_split(
    name: &str,
    names: &[Option<String>],
    types: &[Option<ColumnType>],
    hint: String,
) -> SQLError {
    let mut error = crate::type_resolution::function_resolution_error(
        "42883",
        name,
        names,
        types,
        "does not exist",
    );
    if let SQLError::Diagnostic {
        hint: selected_hint,
        ..
    } = &mut error
    {
        *selected_hint = Some(hint);
    }
    error
}

/// Validate an ordinary built-in aggregate's selected signature before inferring its result or evaluating an input conversion. A bare star is not an unknown-typed argument.
pub(super) fn validate_builtin_aggregate_arguments(
    name: &str,
    binding: Option<&FunctionBinding>,
    arguments: &[crate::ScalarExpr],
    missing_signature: impl FnOnce() -> SQLError,
) -> Result<(), SQLError> {
    let Some(operation) = crate::catalog::aggregates::AggregateOperation::resolve(name, binding)
    else {
        return Ok(());
    };
    if operation.is_ordered_set() {
        return Ok(());
    }
    let direct = DirectArguments::from(arguments);
    let argument_count = match direct {
        DirectArguments::Values(count) => count,
        DirectArguments::Star => 0,
    };
    let accepts = crate::catalog::aggregates::overloads(
        name,
        binding,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    .any(|(entry, _)| {
        let width = entry.argument_types.len();
        if entry.variadic_type() == 0 {
            (width - entry.default_arguments..=width).contains(&argument_count)
        } else {
            argument_count >= width.saturating_sub(1)
        }
    });
    if !accepts {
        return Err(missing_signature());
    }
    validate_parameterless(name, direct)
}

pub(crate) fn validate_parameterless(name: &str, direct: DirectArguments) -> Result<(), SQLError> {
    if matches!(direct, DirectArguments::Values(0)) {
        return Err(SQLError::Routine {
            sqlstate: "42809".into(),
            message: format!("{name}(*) must be used to call a parameterless aggregate function"),
        });
    }
    Ok(())
}

impl super::SchemaScope {
    pub(super) fn bind_ordered_function_for_storage(
        &mut self,
        routines: &dyn crate::routines::RoutineResolution,
        expression: &mut crate::ScalarExpr,
        schema: &crate::RowSchema,
        subqueries: &[crate::plan::QueryPlan],
        params: &[crate::SQLParam],
    ) -> Result<(), SQLError> {
        let resolver =
            self.query_function_type_resolver(routines, expression, schema, subqueries, params)?;
        let crate::ScalarExpr::Func {
            name,
            binding,
            args,
            order_syntax,
            order_by,
            distinct,
            filter,
        } = expression
        else {
            unreachable!("function binding")
        };
        let within_group =
            uses_ordered_arguments(*order_syntax, name, binding.as_ref(), order_by.len());
        let (mut names, mut types, variadic) =
            crate::function_call_argument_signature(args, schema, params, Some(&resolver))?;
        if within_group {
            for order in order_by.iter() {
                names.push(None);
                types.push(
                    crate::common_context_expression_type(
                        &order.expr,
                        schema,
                        params,
                        Some(&resolver),
                    )?
                    .and_then(|ty| {
                        crate::effective_overload_argument_type_with_params(
                            &order.expr,
                            Some(ty),
                            params,
                        )
                    }),
                );
            }
        }
        if let Some((selected, kind)) =
            resolve(name, binding.as_ref(), &names, &types, variadic, &resolver)?
        {
            validate(
                name,
                kind,
                Modifiers {
                    direct: DirectArguments::from(args.as_slice()),
                    ordered: order_by.len(),
                    within_group,
                    distinct: *distinct,
                    filtered: filter.is_some(),
                },
                &names,
                &types,
            )?;
            self.record_routine_dependency(&selected.binding)?;
            self.store_call_selection(name, binding, selected.binding);
            if within_group && *order_syntax == FunctionOrderSyntax::Legacy {
                *order_syntax = FunctionOrderSyntax::WithinGroup;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{is_ordered_set, uses_ordered_arguments, validate_builtin_aggregate_arguments};
    use crate::ast::{FunctionBinding, FunctionOrderSyntax};
    use crate::catalog::{aggregates, builtin_routines};
    use crate::{SQLError, ScalarExpr};
    use uqa_core::memory::ProductionControl;

    #[test]
    fn aggregate_order_uses_the_selected_overload_even_after_renaming() {
        for agg in aggregates::builtin_aggregates() {
            let binding = FunctionBinding::builtin_with_oid(
                "unrelated",
                std::num::NonZeroU32::new(agg.fn_oid),
                None,
            );
            let ordered = agg.signature().kind == aggregates::AggregateKind::OrderedSet;
            assert_eq!(is_ordered_set("other.mode", Some(&binding)), ordered);
            assert_eq!(
                uses_ordered_arguments(FunctionOrderSyntax::Legacy, "sum", Some(&binding), 1),
                ordered,
            );
            if let Some(operation) = aggregates::AggregateOperation::resolve("sum", Some(&binding))
            {
                assert_eq!(operation.is_ordered_set(), ordered);
            }
        }
        let mut shadow = FunctionBinding::builtin_by_name("pg_catalog.mode", None);
        shadow.builtin = false;
        assert!(!is_ordered_set("mode", Some(&shadow)));
        assert!(is_ordered_set(r#""pg_catalog"."mode""#, None));
        assert!(!is_ordered_set(r#"pg_catalog."MODE""#, None));
        assert!(!is_ordered_set("other.mode", None));
    }

    #[test]
    fn selected_parameterless_count_rejects_a_value_argument() {
        let oid = builtin_routines::declaration_oid(
            "pg_catalog.count",
            &[],
            &ProductionControl::uncontrolled(),
        )
        .unwrap()
        .expect("parameterless count");
        let binding = FunctionBinding::builtin_with_oid("count", Some(oid), None);
        let validate = |args: &[ScalarExpr]| {
            validate_builtin_aggregate_arguments("count", Some(&binding), args, || {
                SQLError::Internal("wrong argument count".into())
            })
        };
        validate(&[ScalarExpr::Star]).unwrap();
        assert!(matches!(
            validate(&[ScalarExpr::Literal(uqa_core::Value::Null)]),
            Err(SQLError::Internal(_))
        ));
    }
}
