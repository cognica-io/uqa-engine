//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Binary operator operands take the argument types of their selected SQL operators before planning. An `unknown` literal or parameter is coerced to the type its operator declares, as `PostgreSQL` parse analysis coerces it, and numeric operands keep their selected coercions.

use super::{Binder, BindingCall, ColumnType, Produced, SQLError, ScalarExpr};
use crate::ast::{BinaryOp, FunctionDispatch};
use crate::type_resolution::common::base_type;
use uqa_core::Value;

pub(super) use crate::type_resolution::common::unknown_input;

impl Binder<'_, '_> {
    /// Coerce one operand to the argument type its selected operator declares. An `unknown` literal already carries text, so a text target needs no conversion.
    pub(super) fn operand_cast(
        &mut self,
        expression: &mut ScalarExpr,
        target: &ColumnType,
    ) -> Result<(), SQLError> {
        if crate::type_resolution::keeps_text_operand(expression, target) {
            return Ok(());
        }
        self.common_cast(expression, target)
    }

    /// Bind both operands to the selected operator's argument types.
    pub(super) fn coerce_comparison(
        &mut self,
        types: Option<Produced<[ColumnType; 3]>>,
        lhs: &mut ScalarExpr,
        rhs: &mut ScalarExpr,
    ) -> Result<(), SQLError> {
        if let Some(types) = types {
            self.operand_cast(lhs, &types[0])?;
            self.operand_cast(rhs, &types[1])?;
        }
        Ok(())
    }

    /// `a BETWEEN b AND c` resolves `a >= b` and `a <= c` independently. The shared operand is cast only when both operators select the same type for it.
    pub(super) fn coerce_between(
        &mut self,
        types: [Option<Produced<[ColumnType; 3]>>; 2],
        value: &mut ScalarExpr,
        low: &mut ScalarExpr,
        high: &mut ScalarExpr,
    ) -> Result<(), SQLError> {
        let [low_types, high_types] = types;
        if let Some([_, low_type, _]) = low_types.as_deref() {
            self.operand_cast(low, low_type)?;
        }
        if let Some([_, high_type, _]) = high_types.as_deref() {
            self.operand_cast(high, high_type)?;
        }
        if let (Some(low_types), Some(high_types)) = (low_types, high_types) {
            if low_types[0] == high_types[0] {
                self.operand_cast(value, &low_types[0])?;
            }
        }
        Ok(())
    }

    /// Comparison syntax represented as a call: `IS DISTINCT FROM`, `BETWEEN SYMMETRIC`, `op ANY/ALL (array)` and `NULLIF`.
    pub(super) fn coerce_comparison_call(
        &mut self,
        call: &mut BindingCall,
    ) -> Result<(), SQLError> {
        let Some(binding) = call.binding.as_ref().filter(|binding| binding.builtin) else {
            return Ok(());
        };
        match binding.dispatch {
            Some(dispatch) if dispatch.comparison_operands() => {
                self.coerce_operator_operands(&mut call.binding, &mut call.arguments)
            }
            Some(FunctionDispatch::BetweenSymmetric) => {
                let [value, low, high] = call.arguments.as_mut_slice() else {
                    return Ok(());
                };
                let types = [
                    self.semantic(self.binary_operand_types(BinaryOp::GreaterEqual, value, low))?
                        .flatten(),
                    self.semantic(self.binary_operand_types(BinaryOp::LessEqual, value, high))?
                        .flatten(),
                ];
                self.coerce_between(types, value, low, high)
            }
            _ => Ok(()),
        }
    }

    pub(super) fn coerce_operator_operands(
        &mut self,
        binding: &mut Option<super::FunctionBinding>,
        arguments: &mut [ScalarExpr],
    ) -> Result<(), SQLError> {
        let Some(selection) = self
            .context
            .comparison_operands(binding.as_ref(), arguments)?
        else {
            return Ok(());
        };
        self.operand_cast(&mut arguments[0], &selection.types[0])?;
        if arguments.len() == 2 {
            self.operand_cast(&mut arguments[1], &selection.types[1])?;
        }
        if let Some(target) = selection.array_target {
            self.common_cast(&mut arguments[1], &target)?;
        }
        if let Some(selected) = selection.binding {
            *binding = Some(self.retain(selected));
        }
        Ok(())
    }
}

pub(super) struct ComparisonOperands {
    pub types: Produced<[ColumnType; 3]>,
    pub array_target: Option<Produced<ColumnType>>,
    pub binding: Option<Produced<super::FunctionBinding>>,
}

impl super::context::BinderContext<'_> {
    /// Both scalar owners resolve the same element overload. The operator identity survives later changes to the search path.
    pub(super) fn comparison_operands(
        &self,
        binding: Option<&super::FunctionBinding>,
        arguments: &[ScalarExpr],
    ) -> Result<Option<ComparisonOperands>, SQLError> {
        let Some(binding) = binding.filter(|b| !b.has_selected_operator()) else {
            return Ok(None);
        };
        let control = &self.control;
        if let [left, right] = arguments {
            if left.row_subquery_operands(right).is_some() {
                return Ok(None);
            }
            let lhs = self.semantic(self.common_context(left))?.flatten();
            let rhs = self.semantic(self.common_context(right))?.flatten();
            if (lhs.is_none() && !unknown_input(left)) || (rhs.is_none() && !unknown_input(right)) {
                return Ok(None);
            }
            let Some(selection) = self.semantic(
                crate::type_resolution::BinaryOperatorInput::from(BinaryOp::Equal).signature(
                    lhs.as_deref(),
                    rhs.as_deref(),
                    self.resolver,
                    control,
                ),
            )?
            else {
                return Ok(None);
            };
            return Ok(Some(ComparisonOperands {
                types: selection.types,
                array_target: None,
                binding: selection
                    .declared
                    .map(|(oid, _)| {
                        crate::ast::FunctionBinding::comparison_with_control(
                            binding.dispatch.expect("comparison operation"),
                            binding.input_collation,
                            crate::ast::FunctionValueBinding::Operator(oid),
                            control,
                        )
                    })
                    .transpose()?,
            }));
        }
        let [value, array, ScalarExpr::Literal(Value::Str(token))] = arguments else {
            return Ok(None);
        };
        let value_type = self.semantic(self.common_context(value))?.flatten();
        let array_type = self.semantic(self.common_context(array))?.flatten();
        let element = match array_type.as_deref().map(base_type) {
            None if unknown_input(array) => None,
            Some(ty) => {
                let Some(element) = crate::type_resolution::array_element_type(ty) else {
                    return Ok(None);
                };
                Some(element)
            }
            None => return Ok(None),
        };
        if value_type.is_none() && !unknown_input(value) {
            return Ok(None);
        }
        let Some(selection) =
            self.semantic(crate::type_resolution::BinaryOperatorInput::quantified(
                token,
                value_type.as_deref(),
                element,
                self.resolver,
                control,
            ))?
        else {
            return Ok(None);
        };
        let collation = match binding.input_collation {
            Some(selected) => Some(selected),
            None => self.comparison_collation(value, array, &selection.types)?,
        };
        let selected = selection.array_binding(
            token,
            binding.dispatch.expect("array comparison"),
            collation,
            control,
        )?;
        let array_target = selection.array_target(element, control)?;
        let types = selection.types;
        Ok(Some(ComparisonOperands {
            types,
            array_target,
            binding: Some(selected),
        }))
    }
}

#[cfg(test)]
mod tests;
