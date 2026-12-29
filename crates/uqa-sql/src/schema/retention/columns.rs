//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Node, Result, Walker};
use crate::ast::{
    AutoIncrement, AutoIncrementOwner, ColumnDef, ColumnType, ForeignKeyRef, FunctionBinding,
    FunctionResolutionError, GeneratedColumn, OperatorResolutionError, RoutineInvocationBinding,
};

impl<'a> Walker<'a> {
    pub(super) fn column(&mut self, column: &'a ColumnDef) -> Result<()> {
        let ColumnDef {
            name,
            ty,
            collation_oid: _,
            object_id: _,
            attribute_number: _,
            statistics_target: _,
            array_dimensions: _,
            missing_value,
            primary_key: _,
            not_null: _,
            not_null_explicit: _,
            not_null_name,
            not_null_identity: _,
            not_null_validated: _,
            not_null_no_inherit: _,
            not_null_is_local: _,
            auto_increment,
            unique: _,
            default,
            generated,
            check,
            check_name,
            check_enforced: _,
            check_validated: _,
            check_no_inherit: _,
            check_is_local: _,
            check_object_id: _,
            check_catalog_oid: _,
            default_catalog_oid: _,
            references,
        } = column;
        self.text(name)?;
        self.node(Node::Type(ty))?;
        if let Some(value) = missing_value {
            self.value(value)?;
        }
        self.optional_text(not_null_name.as_ref())?;
        self.optional_text(check_name.as_ref())?;
        self.optional_expr(default.as_ref())?;
        self.optional_expr(check.as_ref())?;
        // Creating an identity column's sequence consumes its declaration, so a catalog generation holds none.
        if let Some(AutoIncrement {
            kind: _,
            sequence,
            owner,
            declaration: _,
        }) = auto_increment
        {
            self.optional_text(sequence.as_ref())?;
            if let Some(AutoIncrementOwner { table, column }) = owner {
                self.text(table)?;
                self.text(column)?;
            }
        }
        if let Some(GeneratedColumn {
            kind: _,
            expression,
            function_dependencies,
        }) = generated
        {
            self.boxed(expression.as_ref(), Node::Expr)?;
            self.children(function_dependencies, Node::Binding)?;
        }
        if let Some(ForeignKeyRef {
            referenced_index: _,
            referenced_key,
            name,
            object_id: _,
            catalog_identity: _,
            table,
            column,
            on_update: _,
            on_delete: _,
            match_type: _,
            enforced: _,
            validated: _,
            deferrable: _,
            initially_deferred: _,
            period: _,
            referenced_partitions,
        }) = references
        {
            self.optional_text(referenced_key.as_ref())?;
            self.optional_text(name.as_ref())?;
            self.text(table)?;
            self.optional_text(column.as_ref())?;
            self.buffer::<crate::ast::ReferencedPartitionConstraint>(
                referenced_partitions.capacity(),
            )?;
            for constraint in referenced_partitions {
                self.text(&constraint.name)?;
            }
        }
        Ok(())
    }

    pub(super) fn ty(&mut self, ty: &ColumnType) -> Result<()> {
        ty.reserve_payload_into(&mut self.memory, &self.control)
    }
    pub(super) fn binding(&mut self, binding: &'a FunctionBinding) -> Result<()> {
        let FunctionBinding {
            object_id: _,
            builtin_oid: _,
            name,
            argument_types,
            builtin: _,
            dispatch: _,
            invocation,
            value_binding,
            resolution_error,
            input_collation: _,
        } = binding;
        self.charge(name.len())?;
        self.texts(argument_types)?;
        if let Some(invocation) = invocation {
            self.charge(size_of::<RoutineInvocationBinding>())?;
            let RoutineInvocationBinding {
                argument_positions,
                argument_targets,
                argument_sources,
                parameter_types,
                return_type,
                variadic_mode: _,
            } = invocation.as_ref();
            self.buffer::<usize>(argument_positions.capacity())?;
            self.texts(argument_targets)?;
            self.buffer::<Option<String>>(argument_sources.capacity())?;
            for source in argument_sources {
                self.optional_text(source.as_ref())?;
            }
            self.texts(parameter_types)?;
            self.optional_text(return_type.as_ref())?;
        }
        if let Some(binding) = value_binding {
            self.charge(size_of::<crate::ast::FunctionValueBinding>())?;
            match binding.as_ref() {
                crate::ast::FunctionValueBinding::CompositeField(field) => {
                    self.ty(&field.result_type)?;
                    if let Some(ty) = &field.changed_type {
                        self.ty(ty)?;
                    }
                }
                crate::ast::FunctionValueBinding::ArrayOperator(_)
                | crate::ast::FunctionValueBinding::Operator(_)
                | crate::ast::FunctionValueBinding::OperatorSyntax(_)
                | crate::ast::FunctionValueBinding::ModelScan(_)
                | crate::ast::FunctionValueBinding::CompositeElement(_)
                | crate::ast::FunctionValueBinding::SQLValue(_)
                | crate::ast::FunctionValueBinding::OperatorNamespace(_) => {}
                crate::ast::FunctionValueBinding::OutputTypes(types) => {
                    self.buffer::<u32>(types.capacity())?;
                }
                crate::ast::FunctionValueBinding::Assignment(assignment) => {
                    self.buffer::<crate::ast::AssignmentPathStep>(assignment.path.capacity())?;
                }
            }
        }
        if let Some(error) = resolution_error {
            self.charge(size_of::<FunctionResolutionError>())?;
            match error.as_ref() {
                FunctionResolutionError::UndefinedFunction { signature } => self.text(signature)?,
                FunctionResolutionError::Operator(error) => {
                    self.charge(size_of::<OperatorResolutionError>())?;
                    let OperatorResolutionError { sqlstate, message } = error.as_ref();
                    self.text(sqlstate)?;
                    self.text(message)?;
                }
            }
        }
        Ok(())
    }
}
