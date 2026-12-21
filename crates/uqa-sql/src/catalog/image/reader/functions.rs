//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed native function metadata preserves original dispatch and invocation contracts.

use super::Fields;
use crate::{
    ast::{ColumnType, FunctionBinding, FunctionValueBinding},
    catalog::foreign_wrapper::ForeignWrapperFunction,
    SQLError,
};

#[derive(Clone, Copy)]
enum BindingStep<'a> {
    Header,
    Arguments(usize),
    Invocation,
    Positions(usize),
    Targets(usize),
    Sources(usize),
    Parameters(usize),
    Value,
    OutputTypes(&'a [u32]),
    ChangedType,
    Assignment(&'a [crate::ast::AssignmentPathStep]),
    Dispatch,
    Error,
    Complete,
}
pub(super) struct Binding<'a> {
    value: &'a FunctionBinding,
    callback: Option<&'a ForeignWrapperFunction>,
    step: BindingStep<'a>,
}
impl<'a> Binding<'a> {
    pub(super) fn new(binding: &'a FunctionBinding) -> Self {
        Self {
            value: binding,
            callback: None,
            step: BindingStep::Header,
        }
    }
    pub(super) fn foreign(function: &'a ForeignWrapperFunction) -> Self {
        Self {
            value: &function.binding,
            callback: Some(function),
            step: BindingStep::Header,
        }
    }
    fn value_binding(&mut self, fields: &mut Fields<'a>, column_type: &mut Option<&'a ColumnType>) {
        self.step = match self.value.value_binding.as_deref() {
            None => {
                fields.scalar([0]);
                BindingStep::Dispatch
            }
            Some(FunctionValueBinding::CompositeField(value)) => {
                fields.scalar([1]);
                fields.composite_field(value);
                *column_type = Some(&value.result_type);
                BindingStep::ChangedType
            }
            Some(FunctionValueBinding::OperatorSyntax(op)) => {
                fields.scalar([5, *op as u8]);
                BindingStep::Dispatch
            }
            Some(FunctionValueBinding::ModelScan(scan)) => {
                let scan = &scan.target;
                fields.scalar([7]);
                fields.scalar(scan.oid.get().to_le_bytes());
                fields.scalar(scan.object_id);
                fields.scalar(scan.schema_generation);
                fields.scalar(scan.operation.get().to_le_bytes());
                BindingStep::Dispatch
            }
            Some(FunctionValueBinding::SQLValue(value)) => {
                let (op, typmod) = value.catalog();
                fields.scalar([crate::catalog::image::SQL_VALUE_TAG, op]);
                fields.scalar(typmod.to_le_bytes());
                BindingStep::Dispatch
            }
            Some(FunctionValueBinding::CompositeElement(oid)) => {
                fields.scalar([crate::catalog::image::COMPOSITE_ELEMENT_TAG]);
                fields.scalar(oid.get().to_le_bytes());
                BindingStep::Dispatch
            }
            Some(FunctionValueBinding::OperatorNamespace(oid)) => {
                fields.scalar([6]);
                fields.scalar(oid.get().to_le_bytes());
                BindingStep::Dispatch
            }
            Some(FunctionValueBinding::ArrayOperator(op)) => {
                fields.scalar([crate::catalog::image::ARRAY_OPERATOR_TAG]);
                fields.scalar(op.oid.get().to_le_bytes());
                fields.scalar(op.left.to_le_bytes());
                fields.scalar(op.right.to_le_bytes());
                BindingStep::Dispatch
            }
            Some(FunctionValueBinding::Operator(oid)) => {
                fields.scalar([4]);
                fields.scalar(oid.get().to_le_bytes());
                BindingStep::Dispatch
            }
            Some(FunctionValueBinding::OutputTypes(types)) => {
                fields.scalar([3]);
                fields.count(types.len());
                BindingStep::OutputTypes(types)
            }
            Some(FunctionValueBinding::Assignment(value)) => {
                fields.scalar([2]);
                fields.count(value.path.len());
                fields.count(value.value_argument);
                BindingStep::Assignment(&value.path)
            }
        };
    }
    fn header(&mut self, fields: &mut Fields<'a>) -> Result<(), SQLError> {
        if let Some(function) = self.callback {
            fields.foreign_callback(function)?;
        } else {
            fields.function_binding(self.value, None);
        }
        self.step = BindingStep::Arguments(0);
        Ok(())
    }
    fn invocation(&mut self, fields: &mut Fields<'a>) {
        fields.flag(self.value.invocation.is_some());
        if let Some(invocation) = self.value.invocation.as_deref() {
            fields.invocation(invocation);
            self.step = BindingStep::Positions(0);
        } else {
            self.step = BindingStep::Value;
        }
    }
    pub(super) fn next(
        &mut self,
        fields: &mut Fields<'a>,
        column_type: &mut Option<&'a ColumnType>,
    ) -> Result<bool, SQLError> {
        loop {
            let binding = self.value;
            match self.step {
                BindingStep::Header => {
                    self.header(fields)?;
                    return Ok(true);
                }
                BindingStep::Arguments(index) => {
                    if let Some(value) = binding.argument_types.get(index) {
                        fields.text(value);
                        self.step = BindingStep::Arguments(index + 1);
                        return Ok(true);
                    }
                    self.step = BindingStep::Invocation;
                }
                BindingStep::Invocation => {
                    self.invocation(fields);
                    return Ok(true);
                }
                BindingStep::Positions(index) => {
                    let value = binding.invocation.as_deref().expect("invocation positions");
                    if let Some(position) = value.argument_positions.get(index) {
                        fields.count(*position);
                        self.step = BindingStep::Positions(index + 1);
                        return Ok(true);
                    }
                    self.step = BindingStep::Targets(0);
                }
                BindingStep::Targets(index) => {
                    let value = binding.invocation.as_deref().expect("invocation targets");
                    if let Some(target) = value.argument_targets.get(index) {
                        fields.text(target);
                        self.step = BindingStep::Targets(index + 1);
                        return Ok(true);
                    }
                    self.step = BindingStep::Sources(0);
                }
                BindingStep::Sources(index) => {
                    let value = binding.invocation.as_deref().expect("invocation sources");
                    if let Some(source) = value.argument_sources.get(index) {
                        fields.optional_text(source.as_deref());
                        self.step = BindingStep::Sources(index + 1);
                        return Ok(true);
                    }
                    self.step = BindingStep::Parameters(0);
                }
                BindingStep::Parameters(index) => {
                    let value = binding
                        .invocation
                        .as_deref()
                        .expect("invocation parameters");
                    if let Some(parameter) = value.parameter_types.get(index) {
                        fields.text(parameter);
                        self.step = BindingStep::Parameters(index + 1);
                        return Ok(true);
                    }
                    self.step = BindingStep::Value;
                }
                BindingStep::Value => {
                    self.value_binding(fields, column_type);
                    return Ok(true);
                }
                BindingStep::OutputTypes([oid, remaining @ ..]) => {
                    fields.scalar(oid.to_le_bytes());
                    self.step = BindingStep::OutputTypes(remaining);
                    return Ok(true);
                }
                BindingStep::ChangedType => {
                    let value = binding.composite_field().expect("composite field payload");
                    self.step = BindingStep::Dispatch;
                    if let Some(value) = value.changed_type.as_ref() {
                        *column_type = fields.column_type(value);
                        return Ok(true);
                    }
                }
                BindingStep::Assignment([step, remaining @ ..]) => {
                    fields.assignment_step(step);
                    self.step = BindingStep::Assignment(remaining);
                    return Ok(true);
                }
                BindingStep::Assignment([]) | BindingStep::OutputTypes([]) => {
                    self.step = BindingStep::Dispatch;
                }
                BindingStep::Dispatch => {
                    if self.callback.is_some() {
                        self.step = BindingStep::Complete;
                    } else {
                        fields.function_dispatch(binding.dispatch);
                        self.step = BindingStep::Error;
                        return Ok(true);
                    }
                }
                BindingStep::Error => {
                    fields.function_resolution_error(binding.resolution_error.as_deref());
                    self.step = BindingStep::Complete;
                    return Ok(true);
                }
                BindingStep::Complete => return Ok(false),
            }
        }
    }
}
