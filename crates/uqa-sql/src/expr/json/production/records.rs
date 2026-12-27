//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! JSON record inputs share one descriptor and conversion path across
//! scalar results, FROM items, set expansion and validation.

mod conversion;

#[cfg(test)]
mod tests;

use crate::ExpressionTypeName as _;

use super::{argument_slots, inline, lexical_access, members, writer};
use crate::{
    ast::FunctionBinding,
    catalog::builtin_routines::{JSONFunction, JSONRecordOperation},
    error::{Result, SQLError},
    expr::{
        composites::{descriptor_with_control, OwnedCompositeTypeDescriptor},
        EngineHook,
    },
    ColumnType,
};
use conversion::{Conversion, Fields};
use uqa_core::{
    json::{JSONStringPolicy, JSONToken},
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};

fn invalid(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message: message.into(),
    }
}

struct Input<'a> {
    function: JSONFunction,
    operation: JSONRecordOperation,
    base: Option<&'a Value>,
    document: &'a Value,
    descriptor: Option<OwnedCompositeTypeDescriptor>,
}

impl<'a> Input<'a> {
    fn bind(
        function: JSONFunction,
        binding: Option<&FunctionBinding>,
        args: &'a [(Option<String>, Value)],
        conversion: &Conversion<'_, '_>,
    ) -> Result<Self> {
        let operation = function
            .record()
            .ok_or_else(|| SQLError::Internal("missing JSON record operation".into()))?;
        let [first, second, _] = argument_slots(function, binding, args, conversion.control)?;
        let (base, document) = if operation.has_base() {
            (first, second)
        } else {
            (None, first)
        };
        let document = document
            .ok_or_else(|| crate::expr::unknown_function_error(function.entry.name, args))?;
        let descriptor = if let Some(value) = base {
            let oid = match value {
                Value::Null | Value::Row(_) => {
                    binding.and_then(FunctionBinding::composite_input_oid)
                }
                Value::Record(record) => record.type_oid(),
                Value::Datum(datum) => Some(datum.type_oid()),
                _ => return Err(function.invalid_base()),
            };
            oid.map(|oid| {
                descriptor_with_control(
                    conversion.engine.composite_types(),
                    oid,
                    conversion.control,
                )
            })
            .transpose()?
        } else {
            None
        };
        Ok(Self {
            function,
            operation,
            base,
            document,
            descriptor,
        })
    }

    fn text(&self, control: &ProductionControl<'_>) -> Result<Option<Produced<String>>> {
        if matches!(self.document, Value::Null) {
            return Ok(None);
        }
        if self.function.binary() {
            return writer::format(&super::input(self.document, control)?, true, control).map(Some);
        }
        Ok(Some(crate::expr::conversion::value_to_string_with_control(
            self.document,
            control,
        )?))
    }

    fn missing_descriptor(&self) -> SQLError {
        SQLError::Diagnostic {
                sqlstate: "0A000".into(),
                detail: None,
                hint: Some("Provide a non-null record argument, or call the function in the FROM clause using a column definition list.".into()),
                message: format!("could not determine row type for result of {}",self.function.entry.name),
            }
    }

    fn scalar(&self, conversion: &Conversion<'_, '_>) -> Result<Produced<Value>> {
        let control = conversion.control;
        if matches!(self.document, Value::Null)
            && (self.base.is_none()
                || self.descriptor.is_some()
                || matches!(self.base, Some(Value::Row(_))))
        {
            if self.operation == JSONRecordOperation::Validate {
                return inline(Value::Null, control);
            }
            return Ok(control.copy_value(self.base.unwrap_or(&Value::Null))?);
        }
        let text = self.text(control)?;
        let fields = || {
            Fields::read(
                text.as_deref()
                    .ok_or_else(|| SQLError::Internal("missing JSON record input".into()))?,
                control,
            )
        };
        let result = if let Some(descriptor) = self.descriptor.as_deref() {
            fields().and_then(|fields| conversion.named(&fields, descriptor, self.base))
        } else if let Some(Value::Row(row)) = self.base {
            fields().and_then(|fields| {
                let values = conversion.anonymous(Some(&fields), row, None)?;
                let descriptor = row
                    .descriptor()
                    .ok_or_else(|| SQLError::Internal("anonymous row has no descriptor".into()))?;
                let (row, memory) = uqa_core::RowValue::typed_shared_with_control(
                    values,
                    descriptor.clone(),
                    control,
                )?
                .into_parts();
                Ok(control.finish(Value::Row(row), memory)?)
            })
        } else {
            return Err(self.missing_descriptor());
        };
        if self.operation != JSONRecordOperation::Validate {
            return result;
        }
        let valid = match result {
            Ok(_) => true,
            Err(error)
                if error
                    .sqlstate()
                    .is_some_and(|s| s.starts_with("22") || s.starts_with("23")) =>
            {
                false
            }
            Err(error) => return Err(error),
        };
        inline(Value::Bool(valid), control)
    }
}

pub(super) fn record_scalar(
    function: JSONFunction,
    binding: Option<&FunctionBinding>,
    args: &[(Option<String>, Value)],
    engine: &dyn EngineHook,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let conversion = Conversion { engine, control };
    Input::bind(function, binding, args, &conversion)?.scalar(&conversion)
}

pub(super) fn rows(
    function: JSONFunction,
    binding: Option<&FunctionBinding>,
    args: &[(Option<String>, Value)],
    columns: (&[String], &[String]),
    engine: &dyn EngineHook,
    control: &ProductionControl<'_>,
) -> Result<members::Rows> {
    let conversion = Conversion { engine, control };
    let input = Input::bind(function, binding, args, &conversion)?;
    if input.descriptor.is_none()
        && columns.1.is_empty()
        && !matches!(input.base, Some(Value::Row(_)))
    {
        return Err(input.missing_descriptor());
    }
    let mut types = ProductionVec::new(*control);
    for name in columns.1 {
        let ty = match engine.resolve_type_name_with_control(name, control)? {
            Some(ty) => ty,
            None => ColumnType::from_expression_type_name_with_control(name, control)?,
        };
        types.push_produced(ty)?;
    }
    let mut rows = members::Rows::new(control);
    let mut emit = |source: Option<&str>| -> Result<()> {
        let fields = source.map(|text| Fields::read(text, control)).transpose()?;
        if let Some(Value::Row(row)) = input.base {
            rows.push(
                conversion.anonymous(
                    fields.as_ref(),
                    row,
                    (!types.is_empty()).then_some(&*types),
                )?,
                control,
            )?;
            return Ok(());
        }
        let mut values = ProductionVec::new(*control);
        let mut field = |name: &str, ty: &ColumnType| -> Result<()> {
            let value = if fields.is_none() && input.base.is_none_or(|v| matches!(v, Value::Null)) {
                inline(Value::Null, control)?
            } else {
                conversion.field(fields.as_ref(), name, ty, input.base)?
            };
            values.push_produced(value)?;
            Ok(())
        };
        if let Some(descriptor) = input.descriptor.as_deref() {
            for attr in &descriptor.attributes {
                field(&attr.name, &attr.ty)?;
            }
        } else {
            for (name, ty) in columns.0.iter().zip(types.iter()) {
                field(name, ty)?;
            }
        }
        rows.push(values.finish()?, control)?;
        Ok(())
    };
    let text = input.text(control)?;
    if !input.operation.returns_set() {
        emit(text.as_deref().map(String::as_str))?;
    } else if let Some(source) = text {
        lexical_access::visit_members(
            &source,
            JSONStringPolicy::NulFreeText,
            control,
            |token| {
                if token == JSONToken::StartArray {
                    return Ok(JSONToken::EndArray);
                }
                let kind = if function.binary() {
                    "a non-array"
                } else if token == JSONToken::StartObject {
                    "an object"
                } else {
                    "a scalar"
                };
                Err(invalid(format!(
                    "cannot call {} on {kind}",
                    function.entry.name
                )))
            },
            |_, token, member| {
                if token != JSONToken::StartObject {
                    return Err(invalid(format!(
                        "argument of {} must be an array of objects",
                        function.entry.name
                    )));
                }
                emit(Some(member))
            },
        )?;
    }
    Ok(rows)
}
