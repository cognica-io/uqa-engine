//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed arguments of text output procedures. Conversion follows the selected type and happens only when the procedure consumes that argument.

use super::{EngineHook, EngineValueCatalog, Result, SQLValueCatalog};
use crate::{
    ast::{ExpressionPseudoType, FunctionBinding, RoutineVariadicMode},
    catalog::builtin_routines::TextOutputFunction,
    ColumnType, SQLError,
};
use std::borrow::Cow;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};

enum Elements<'a> {
    Empty,
    Array(&'a uqa_core::ArrayValue),
    Nested(Produced<Vec<&'a Value>>),
}

pub(super) struct Arguments<'a> {
    ordinary: &'a [Value],
    elements: Elements<'a>,
    types: Option<&'a [u32]>,
    engine: Option<&'a dyn EngineHook>,
}

impl<'a> Arguments<'a> {
    pub(super) fn untyped(values: &'a [Value]) -> Self {
        Self {
            ordinary: values,
            elements: Elements::Empty,
            types: None,
            engine: None,
        }
    }

    fn bound(
        operation: TextOutputFunction,
        values: &'a [Value],
        binding: &'a FunctionBinding,
        engine: Option<&'a dyn EngineHook>,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>> {
        let types = binding
            .output_types()
            .filter(|types| types.len() == values.len())
            .ok_or_else(|| SQLError::Internal("text output call lost its argument types".into()))?;
        let mut arguments = Self {
            types: Some(types),
            engine,
            ..Self::untyped(values)
        };
        if let Some(RoutineVariadicMode::Explicit { parameter_index }) = binding
            .invocation
            .as_deref()
            .map(|invocation| invocation.variadic_mode)
        {
            let (array, fixed) = values
                .split_last()
                .filter(|(_, fixed)| fixed.len() == parameter_index)
                .ok_or_else(|| SQLError::Internal("invalid variadic text output call".into()))?;
            arguments.ordinary = fixed;
            arguments.elements = if let Some(array) = array.array_view() {
                Elements::Array(array)
            } else {
                match array {
                    Value::Null if operation == TextOutputFunction::Format => Elements::Empty,
                    Value::Null => return Ok(None),
                    Value::List(values) => {
                        let mut elements = ProductionVec::new(*control);
                        super::variadic_any::visit_elements(values, &mut |value| {
                            elements.push_copy(value)
                        })?;
                        Elements::Nested(elements.finish()?)
                    }
                    _ => return Err(super::variadic_any::not_an_array()),
                }
            };
        }
        Ok(Some(arguments))
    }

    pub(super) fn get(
        &self,
        index: usize,
        control: &ProductionControl<'_>,
    ) -> Result<Option<&'a Value>> {
        if let Some(value) = self.ordinary.get(index) {
            return Ok(Some(value));
        }
        let index = index - self.ordinary.len();
        Ok(match &self.elements {
            Elements::Empty => None,
            Elements::Array(array) => array.element_at_row_major_with_control(index, control)?,
            Elements::Nested(values) => values.get(index).copied(),
        })
    }

    pub(super) fn text(
        &self,
        index: usize,
        value: &'a Value,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Cow<'a, str>>> {
        let oid = self
            .types
            .and_then(|types| types.get(index.min(self.ordinary.len())))
            .copied();
        let Some(oid) = oid.filter(|oid| *oid != ExpressionPseudoType::Unknown as u32) else {
            if let Value::Bool(boolean) = value {
                return Ok(control.finish(
                    Cow::Borrowed(if *boolean { "t" } else { "f" }),
                    control.empty_reservation(),
                )?);
            }
            return super::conversion::argument_text(value, control);
        };
        let catalog = self.engine.map(EngineValueCatalog);
        let ty = super::value_catalog::type_by_oid_with_control(
            oid,
            catalog.as_ref().map(|c| c as &dyn SQLValueCatalog),
            control,
        )?;
        if matches!(
            (&*ty, value),
            (
                ColumnType::Text | ColumnType::Varchar(_) | ColumnType::Name,
                Value::Str(_)
            )
        ) {
            return super::conversion::argument_text(value, control);
        }
        let (text, memory) =
            crate::result::format_postgres_text_with_control(value, &ty, self.engine, control)?
                .into_parts();
        Ok(control.finish(Cow::Owned(text), memory)?)
    }
}

pub(super) fn evaluate(
    operation: TextOutputFunction,
    binding: &FunctionBinding,
    values: &[Value],
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let Some(arguments) = Arguments::bound(operation, values, binding, engine, control)? else {
        return Ok(control.finish(Value::Null, control.empty_reservation())?);
    };
    match operation {
        TextOutputFunction::Format => super::scalar_math::format(&arguments, control),
        TextOutputFunction::Concat | TextOutputFunction::ConcatWithSeparator => {
            super::scalar_core::concatenate(
                &arguments,
                operation == TextOutputFunction::ConcatWithSeparator,
                control,
            )
        }
    }
}
