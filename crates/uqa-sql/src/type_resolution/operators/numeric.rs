//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Numeric operator signatures are independent of ordinary function overloads.

use crate::ast::{ColumnType, FunctionBinding, NumericOperator};
use crate::{schema::ScalarTypeSchema, FunctionTypeResolver, SQLError, SQLParam, ScalarExpr};
use uqa_core::memory::{Produced, ProductionControl};

/// Parser input for an operator whose concrete signature is selected from its operands.
#[derive(Clone, Copy)]
pub(crate) enum OperatorCall {
    Numeric(NumericOperator),
    Catalog(&'static str),
}

impl From<NumericOperator> for OperatorCall {
    fn from(operator: NumericOperator) -> Self {
        Self::Numeric(operator)
    }
}

impl OperatorCall {
    pub(crate) fn from_dispatch(
        name: &str,
        dispatch: Option<crate::ast::FunctionDispatch>,
    ) -> Result<Option<Self>, SQLError> {
        use crate::ast::FunctionDispatch;
        Ok(match dispatch {
            Some(FunctionDispatch::NumericOperator(operator)) => Some(Self::Numeric(operator)),
            Some(FunctionDispatch::CatalogBinary) => {
                let (name, ..) = super::catalog::named(name)
                    .next()
                    .ok_or_else(|| SQLError::Unsupported(format!("operator `{name}`")))?;
                Some(Self::Catalog(name))
            }
            _ => None,
        })
    }

    pub(crate) fn types(
        self,
        arguments: &[Option<ColumnType>],
        resolver: Option<&dyn FunctionTypeResolver>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<NumericOperatorTypes>, SQLError> {
        if let [left, right] = arguments {
            let (left, right) = (left.as_ref(), right.as_ref());
            if super::resolution::declared_range_input(left, right) {
                let name = match self {
                    Self::Numeric(operator) => operator.symbol(),
                    Self::Catalog(name) => name,
                };
                let types = super::resolution::select_catalog_operator_types(
                    name,
                    left,
                    right,
                    resolver.and_then(|resolver| resolver.enum_labels()),
                    control,
                )?;
                return production::binary_selection(name, types, control);
            }
        }
        match self {
            Self::Numeric(operator) => {
                numeric_operator_types_with_control(operator, arguments, control)
            }
            Self::Catalog(name) => {
                let [left, right] = arguments else {
                    return Err(SQLError::Internal(
                        "invalid binary operator operands".into(),
                    ));
                };
                production::binary_operator_types(name, left.as_ref(), right.as_ref(), control)
            }
        }
    }

    pub(crate) fn dispatch(
        self,
        selected: &NumericOperatorTypes,
        control: &ProductionControl<'_>,
    ) -> Result<Option<crate::ast::FunctionDispatch>, SQLError> {
        let dispatch = selected.predicate_dispatch(control)?;
        if let (Self::Catalog(name), None) = (self, dispatch) {
            return Err(SQLError::Unsupported(format!("operator `{name}`")));
        }
        Ok(dispatch)
    }
}

#[derive(Debug)]
pub struct NumericOperatorTypes {
    pub arguments: Vec<ColumnType>,
    pub result: ColumnType,
    pub oid: i64,
    pub function_oid: i64,
}

impl NumericOperatorTypes {
    /// A retained operator keeps the signature that won in the defining search path.
    /// A later shadow may require the namespace to re-create the same expression.
    pub(crate) fn retain_operator(
        &self,
        operator: OperatorCall,
        binding: &mut crate::ast::FunctionBinding,
        memory: &mut Option<uqa_core::memory::MemoryReservation>,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        use crate::ast::FunctionValueBinding;
        let dispatch = operator.dispatch(self, control)?;
        let (names, extra) = self.argument_names(control)?.into_parts();
        let oid = u32::try_from(self.oid)
            .ok()
            .and_then(std::num::NonZeroU32::new)
            .ok_or_else(|| SQLError::Internal("invalid operator identity".into()))?;
        let value = FunctionValueBinding::Operator(oid);
        if let Some(slot) = binding.value_binding.as_mut() {
            **slot = value;
        } else {
            let lease = control.reserve(size_of::<FunctionValueBinding>())?;
            binding.value_binding = Some(Box::new(value));
            *memory = control.combine(memory.take(), lease);
        }
        *memory = control.combine(memory.take(), extra);
        if let Some(dispatch) = dispatch {
            binding.dispatch = Some(dispatch);
        }
        binding.argument_types = names;
        Ok(())
    }

    pub(crate) fn argument_names(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<String>>, SQLError> {
        Ok(
            crate::type_resolution::overload_resolution::declared_argument_type_names(
                &self.arguments,
                control,
            )?,
        )
    }

    pub(crate) fn predicate_dispatch(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<crate::ast::FunctionDispatch>, SQLError> {
        let [left, right] = self.arguments.as_slice() else {
            return Ok(None);
        };
        if self.result != ColumnType::Boolean {
            return Ok(None);
        }
        let entry = super::binary_operator_by_oid(self.oid)
            .ok_or_else(|| SQLError::Internal("unknown selected binary operator".into()))?;
        entry.predicate_dispatch([left, right], control)
    }
}

pub(in crate::type_resolution) fn bind_call(
    operator: OperatorCall,
    binding: &mut FunctionBinding,
    arguments: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: Option<&dyn FunctionTypeResolver>,
) -> Option<Produced<NumericOperatorTypes>> {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let mut infer = |argument: &ScalarExpr| {
        crate::common_context_expression_type(argument, schema, params, resolver)?
            .map(|ty| {
                control
                    .finish(ty, control.empty_reservation())
                    .map_err(Into::into)
            })
            .transpose()
    };
    // This legacy best-effort API leaves inference failures deferred, including errors returned by a custom resolver. The controlled entry propagates resource failures to its caller.
    bind_call_in_place_with_control(
        operator, binding, arguments, &mut None, &mut infer, resolver, &control,
    )
    .ok()
    .flatten()
}

mod binding;
mod owned;
pub(in crate::type_resolution) use binding::bind_call_in_place_with_control;
pub(in crate::type_resolution) use owned::bind_owned_call;

mod production;
pub use production::numeric_operator_types_with_control;
pub(super) use production::{append_prefix, binary_selection, prefix_operator_types};

/// Select a built-in operator using its operands, without consulting the SQL routine namespace.
pub fn numeric_operator_types(
    operator: NumericOperator,
    arguments: &[Option<ColumnType>],
) -> Result<NumericOperatorTypes, SQLError> {
    numeric_operator_types_with_control(
        operator,
        arguments,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .map(|selected| {
        selected
            .into_uncontrolled()
            .expect("ordinary operator selection has no reservation")
    })
}
