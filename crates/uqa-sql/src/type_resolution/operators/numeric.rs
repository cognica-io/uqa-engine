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
        control: &ProductionControl<'_>,
    ) -> Result<Produced<NumericOperatorTypes>, SQLError> {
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
        let dispatch = selected.range_dispatch(control)?;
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
    pub(crate) fn argument_names(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<String>>, SQLError> {
        let mut names = uqa_core::memory::ProductionVec::new(*control);
        names.reserve(self.arguments.len())?;
        for ty in &self.arguments {
            names.push_produced(ty.sql_name_with_control(control)?)?;
        }
        Ok(names.finish()?)
    }

    pub(crate) fn range_dispatch(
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
        entry.range_dispatch([left, right], control)
    }
}

pub(in crate::type_resolution) fn bind_call(
    operator: OperatorCall,
    binding: &mut FunctionBinding,
    arguments: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: Option<&dyn FunctionTypeResolver>,
) {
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
    let _ = bind_call_in_place_with_control(
        operator, binding, arguments, &mut None, &mut infer, &control,
    );
}

mod binding;
mod owned;
pub(in crate::type_resolution) use binding::bind_call_in_place_with_control;
pub(in crate::type_resolution) use owned::bind_owned_call;

mod production;
pub use production::numeric_operator_types_with_control;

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
