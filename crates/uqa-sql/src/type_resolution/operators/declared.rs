//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve database-local operators and bootstrap signatures in a single candidate set.

use super::{numeric, resolution, BinaryOperatorInput};
use crate::{
    catalog::{
        operators::{
            builtin_operator,
            declared::{OperatorSearch, StoredOperator},
        },
        VirtualRelation,
    },
    expr::{type_by_oid_with_control, SQLValueCatalog},
    type_resolution::{
        overload_resolution::select_local_builtin_in_catalog, BuiltinFunctionOverload,
        FunctionTypeResolver,
    },
    ColumnType, SQLError,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

pub(super) fn shadowed(local: &[StoredOperator], oid: i64) -> bool {
    if local.is_empty() {
        return false;
    }
    u32::try_from(oid)
        .ok()
        .and_then(builtin_operator)
        .is_some_and(|op| local.iter().any(|row| row.arguments.matches(op)))
}

impl<'a> BinaryOperatorInput<'a> {
    /// The operator token has no period. A delimited schema identifier can contain periods.
    pub(crate) fn from_token(token: &'a str) -> Self {
        let (schema, name) = token
            .rsplit_once('.')
            .map_or((None, token), |(schema, name)| (Some(schema), name));
        Self::Named { schema, name }
    }

    pub(crate) fn declared(
        self,
        inputs: &[Option<&ColumnType>],
        resolver: Option<&dyn FunctionTypeResolver>,
        control: &ProductionControl<'_>,
    ) -> Result<Option<StoredOperator>, SQLError> {
        let schema = self.schema();
        if let (Some(schema), Some(resolver)) = (schema, resolver) {
            resolver.require_namespace_usage_with_control(schema, control)?;
        }
        let bootstrap = schema.is_none_or(|s| s == VirtualRelation::PgOperator.namespace());
        let Some(catalog) = resolver
            .and_then(|r| r.enum_labels())
            .filter(|catalog| catalog.value_has_operators())
        else {
            return self.no_declaration(inputs, bootstrap);
        };
        let search = OperatorSearch {
            schema,
            name: self.name(),
            arity: inputs.len(),
        };
        let local = catalog.value_operators(search, control)?;
        if local.is_empty() {
            return self.no_declaration(inputs, bootstrap);
        }
        let mut candidates = ProductionVec::new(*control);
        for row in local.iter() {
            control.check()?;
            candidates.push_produced(signature(row, catalog, control)?)?;
        }
        if bootstrap {
            match inputs {
                [_, _] => resolution::append_binary(
                    &mut candidates,
                    self.name(),
                    inputs[0],
                    inputs[1],
                    &local,
                    Some(catalog),
                    control,
                )?,
                [_] => numeric::append_prefix(&mut candidates, self.name(), &local, control)?,
                _ => return Err(SQLError::Internal("invalid operator arity".into())),
            }
        }
        let candidates = candidates.finish()?;
        let chosen = self.rank(inputs, &candidates, catalog, control)?;
        let row = local.get(chosen).copied();
        if row.is_some_and(|row| row.implementation.is_none()) {
            return Err(SQLError::Routine {
                sqlstate: "42883".into(),
                message: {
                    let operand = super::super::operator_errors::operand_name;
                    let name = self.name();
                    match inputs {
                        [left, right] => format!(
                            "operator is only a shell: {} {name} {}",
                            operand(*left),
                            operand(*right)
                        ),
                        [right] => format!("operator is only a shell: {name} {}", operand(*right)),
                        _ => unreachable!("unary or binary operator"),
                    }
                },
            });
        }
        Ok(row)
    }

    fn no_declaration(
        self,
        inputs: &[Option<&ColumnType>],
        bootstrap: bool,
    ) -> Result<Option<StoredOperator>, SQLError> {
        if bootstrap {
            Ok(None)
        } else {
            Err(self.diagnostic(inputs, false))
        }
    }

    fn rank(
        self,
        inputs: &[Option<&ColumnType>],
        candidates: &[BuiltinFunctionOverload],
        catalog: &dyn SQLValueCatalog,
        control: &ProductionControl<'_>,
    ) -> Result<usize, SQLError> {
        // A single unknown operand is assumed to have the other operand's type for exact matching.
        let mut types = ProductionVec::new(*control);
        for ty in inputs {
            let input = match ty {
                Some(ty) => {
                    let (ty, memory) = ty
                        .without_type_modifiers_with_control(control)?
                        .into_parts();
                    control.finish(Some(ty), memory)?
                }
                None => control.finish(None, control.empty_reservation())?,
            };
            types.push_produced(input)?;
        }
        let types = types.finish()?;
        if let [left, right] = types.as_slice() {
            if let (Some(lhs), Some(rhs)) = (
                left.as_ref().or(right.as_ref()),
                right.as_ref().or(left.as_ref()),
            ) {
                if let Some(index) = candidates.iter().position(|candidate| {
                    matches!(candidate.argument_types.as_slice(), [a,b] if a == lhs && b == rhs)
                }) {
                    return Ok(index);
                }
            }
        }
        let selected = select_local_builtin_in_catalog(
            self.name(),
            None,
            &[None, None][..inputs.len()],
            &types,
            candidates,
            Some(catalog),
            control,
        )
        .map_err(|error| match error.sqlstate() {
            Some("42883") => self.diagnostic(inputs, false),
            Some("42725") => self.diagnostic(inputs, true),
            _ => error,
        })?;
        candidates
            .iter()
            .position(|c| std::ptr::eq(c, selected.builtin))
            .ok_or_else(|| {
                SQLError::Internal("selected operator outside its catalog candidates".into())
            })
    }

    pub(crate) fn diagnostic(self, inputs: &[Option<&ColumnType>], ambiguous: bool) -> SQLError {
        let qualified;
        let name = if let Some(schema) = self.schema() {
            qualified = format!("{}.{}", crate::expr::quote_ident(schema), self.name());
            qualified.as_str()
        } else {
            self.name()
        };
        match inputs {
            [lhs, rhs] if ambiguous => {
                crate::type_resolution::ambiguous_binary_operator(*lhs, name, *rhs)
            }
            [lhs, rhs] => crate::type_resolution::undefined_binary_operator(*lhs, name, *rhs),
            [rhs] => {
                let operand = super::super::operator_errors::operand_name(*rhs);
                if ambiguous {
                    crate::type_resolution::ambiguous_prefix_operator(name, &operand)
                } else {
                    crate::type_resolution::undefined_prefix_operator(name, &operand)
                }
            }
            _ => SQLError::Internal("invalid operator arity".into()),
        }
    }
}

fn signature(
    row: &StoredOperator,
    catalog: &dyn SQLValueCatalog,
    control: &ProductionControl<'_>,
) -> Result<Produced<BuiltinFunctionOverload>, SQLError> {
    let ty =
        |oid: std::num::NonZeroU32| type_by_oid_with_control(oid.get(), Some(catalog), control);
    let token = row.symbol.as_str();
    let output = match row.implementation {
        Some(body) => ty(body.result)?,
        None => control.finish(ColumnType::Void, control.empty_reservation())?,
    };
    let right = ty(row.arguments.right)?;
    if let Some(left) = row.arguments.left {
        resolution::overload(token, [ty(left)?, right], output, control)
    } else {
        resolution::overload(token, [right], output, control)
    }
}
use crate::ast::{FunctionBinding, FunctionDispatch, FunctionValueBinding};

/// A slot selected by the catalog. The symbol ceases to participate in resolution here.
pub(crate) struct SelectedOperator {
    pub(crate) binding: Produced<FunctionBinding>,
    pub(crate) arguments: Produced<Vec<ColumnType>>,
    pub(crate) output: Produced<ColumnType>,
}

impl<'a> BinaryOperatorInput<'a> {
    pub(crate) fn call(name: &'a str, binding: Option<&FunctionBinding>) -> Option<Self> {
        let binding = binding?;
        if binding.operator_oid().is_some() || binding.is_qualified_builtin_operator() {
            return None;
        }
        if let Some(operator) = binding.scalar_operator() {
            return Some(Self::from_token(operator.symbol()));
        }
        match binding.dispatch? {
            FunctionDispatch::CatalogBinary => Some(Self::from_token(name)),
            FunctionDispatch::NumericOperator(operation) => {
                Some(Self::from_token(operation.symbol()))
            }
            FunctionDispatch::Pattern {
                operator,
                oid: None,
            } => Some(Self::from_token(operator.symbol())),
            FunctionDispatch::Concat { oid: None } => Some(Self::from_token(
                crate::type_resolution::concatenation::SYMBOL,
            )),
            dispatch => dispatch.json_extraction_symbol().map(Self::from_token),
        }
    }

    fn select_builtin(
        self,
        inputs: &[Option<&ColumnType>],
        resolver: &dyn FunctionTypeResolver,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<super::NumericOperatorTypes>, SQLError> {
        let [left, right] = inputs else {
            return numeric::prefix_operator_types(self.name(), inputs[0], control);
        };
        let types = self.types(*left, *right, Some(resolver), control)?;
        numeric::binary_selection(self.name(), types, control)
    }

    pub(crate) fn select_call(
        self,
        inputs: &[Option<&ColumnType>],
        resolver: Option<&dyn FunctionTypeResolver>,
        control: &ProductionControl<'_>,
    ) -> Result<Option<SelectedOperator>, SQLError> {
        let Some(resolver) = resolver else {
            return Ok(None);
        };
        let (oid, identity, arguments, output) = if let Some(row) =
            self.declared(inputs, Some(resolver), control)?
        {
            let signature = row.implementation.expect("operator has a procedure");
            let catalog = resolver.enum_labels().expect("local operator catalog");
            let mut arguments = ProductionVec::new(*control);
            for oid in row.arguments.inputs() {
                arguments.push_produced(type_by_oid_with_control(
                    oid.get(),
                    Some(catalog),
                    control,
                )?)?;
            }
            let output = type_by_oid_with_control(signature.result.get(), Some(catalog), control)?;
            let identity = catalog.value_operator_procedure(signature.function.get(), control)?;
            (row.oid, identity, arguments.finish()?, output)
        } else if self.schema().is_some()
            || matches!(self, Self::Named { name, .. } if catalog_scalar(name, inputs))
        {
            let op = self.select_builtin(inputs, resolver, control)?;
            let entry = builtin_operator(
                u32::try_from(op.oid).map_err(|_| self.diagnostic(inputs, false))?,
            )
            .ok_or_else(|| self.diagnostic(inputs, false))?;
            let identity =
                FunctionBinding::catalog_procedure(entry.procedure().identity(), control)?;
            let (op, memory) = op.into_parts();
            let output = op.result.clone_with_control(control)?;
            let arguments = control.finish(op.arguments, memory)?;
            (
                std::num::NonZeroU32::new(entry.oid).expect("builtin operator OID"),
                identity,
                arguments,
                output,
            )
        } else {
            if matches!(self, Self::Named { .. })
                && crate::compiler::OperatorLowering::from_syntax(self.name()).is_none()
                && crate::catalog::operators::Kernel::prefix(self.name()).is_none()
            {
                return Err(self.diagnostic(inputs, false));
            }
            return Ok(None);
        };
        let binding = bind_operator(oid, identity, &arguments, resolver, control)?;
        Ok(Some(SelectedOperator {
            binding,
            arguments,
            output,
        }))
    }
}

impl super::reference::OperatorSignature {
    /// Only database-local operators require a procedure binding. A qualified
    /// bootstrap operator retains its own lowering and input collation.
    pub(crate) fn declared_binding(
        &self,
        resolver: &dyn FunctionTypeResolver,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<FunctionBinding>>, SQLError> {
        let Some((oid, procedure)) = self.declared else {
            return Ok(None);
        };
        let catalog = resolver
            .enum_labels()
            .ok_or_else(|| SQLError::Internal("missing operator catalog".into()))?;
        let identity = catalog.value_operator_procedure(procedure.get(), control)?;
        bind_operator(oid, identity, &self.types[..2], resolver, control).map(Some)
    }
}

// The match token is shared with text retrieval. The types of the operands decide which operation owns it, including when the path comes from a column or parameter.
fn catalog_scalar(name: &str, inputs: &[Option<&ColumnType>]) -> bool {
    use crate::{catalog::operators::ScalarOperator, type_resolution::common::base_type};
    if super::binary_overloads(name).any(|row| {
        crate::catalog::operators::Kernel::signature_predicate(row).is_some()
            && inputs
                .iter()
                .zip([row.left, row.right])
                .any(|(source, expected)| {
                    source.is_some_and(|ty| {
                        crate::catalog::type_metadata::pg_type_oid(base_type(ty)) == expected as i64
                    })
                })
    }) {
        return true;
    }
    let Some(op) = ScalarOperator::from_symbol(name) else {
        return false;
    };
    if let (ScalarOperator::Match, [left, right]) = (op, inputs) {
        return matches!(
            left.map(base_type),
            Some(ColumnType::JSONB | ColumnType::JSON)
        ) || matches!(right.map(base_type), Some(ColumnType::JSONPath));
    }
    op.uses_catalog_procedure()
}

fn bind_operator(
    oid: std::num::NonZeroU32,
    identity: Produced<FunctionBinding>,
    arguments: &[ColumnType],
    resolver: &dyn FunctionTypeResolver,
    control: &ProductionControl<'_>,
) -> Result<Produced<FunctionBinding>, SQLError> {
    let selected = bind_procedure(identity, arguments, resolver, control)?;
    let (mut binding, memory) = selected.into_parts();
    let charge = control.reserve(size_of::<FunctionValueBinding>())?;
    binding.value_binding = Some(Box::new(FunctionValueBinding::Operator(oid)));
    Ok(control.finish(binding, control.combine(memory, charge))?)
}

fn bind_procedure(
    identity: Produced<FunctionBinding>,
    arguments: &[ColumnType],
    resolver: &dyn FunctionTypeResolver,
    control: &ProductionControl<'_>,
) -> Result<Produced<FunctionBinding>, SQLError> {
    let mut types = ProductionVec::new(*control);
    for argument in arguments {
        let (ty, memory) = argument.clone_with_control(control)?.into_parts();
        types.push_produced(control.finish(Some(ty), memory)?)?;
    }
    let types = types.finish()?;
    let names = [None, None];
    let call = crate::type_resolution::RoutineCallDescriptor {
        argument_names: &names[..types.len()],
        argument_types: &types,
        explicit_variadic: false,
    };
    let selected = if let Some(selected) =
        call.resolve_catalog_scalar(&identity.name, Some(&identity), Some(resolver), control)?
    {
        selected
    } else {
        resolver
            .resolve_function_overload_with_control(
                &identity.name,
                Some(&identity),
                call.argument_names,
                &types,
                false,
                control,
            )?
            .ok_or_else(|| {
                SQLError::Internal(format!("missing operator function {}", identity.name))
            })?
    };
    Ok(selected.binding.clone_with_control(control)?)
}
