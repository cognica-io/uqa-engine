//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `anycompatiblearray` and `anycompatible` arguments of the built-in array functions: `unknown` literals and parameters take the element type selected by the known arguments, or its array type.

use super::{Binder, BindingCall, ColumnType, SQLError};
use crate::type_resolution::functions::compatible_array_result_type;

impl Binder<'_, '_> {
    pub(super) fn coerce_compatible_array_call(
        &mut self,
        call: &mut BindingCall,
    ) -> Result<(), SQLError> {
        let Some(family) = crate::catalog::builtin_routines::CompatibleArrayCall::for_call(
            &call.name,
            call.binding.as_ref(),
            call.arguments.len(),
        ) else {
            return Ok(());
        };
        let width = family.width();
        if call.arguments.len() < width {
            return Ok(());
        }
        let mut known = Vec::with_capacity(width);
        for argument in &call.arguments[..width] {
            if crate::scalar_call_argument(argument).is_ok_and(|argument| argument.name.is_some()) {
                return Ok(());
            }
            known.push(
                self.semantic(self.common_context(argument))?
                    .flatten()
                    .map(|ty| (*ty).clone()),
            );
        }
        let Some(array) = self
            .semantic(compatible_array_result_type(
                family,
                &known,
                &self.context.control,
            ))?
            .flatten()
        else {
            return Ok(());
        };
        let ColumnType::Array(element) = &*array else {
            return Ok(());
        };
        let element = (**element).clone();
        let array = (*array).clone();
        for (position, ty) in known.iter().enumerate() {
            if ty.is_none() {
                let target = if family.is_array(position) {
                    &array
                } else {
                    &element
                };
                self.common_cast(&mut call.arguments[position], target)?;
            }
        }
        for (position, ty) in family.fixed_parameters() {
            if let Some(argument) = call.arguments.get_mut(position) {
                if self
                    .semantic(self.common_context(argument))?
                    .flatten()
                    .is_none()
                {
                    self.common_cast(argument, ty)?;
                }
            }
        }
        Ok(())
    }
}
