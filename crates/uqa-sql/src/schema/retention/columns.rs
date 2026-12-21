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

    fn type_name(&mut self, schema: &'a String, name: &'a String) -> Result<()> {
        self.text(schema)?;
        self.text(name)
    }

    pub(super) fn ty(&mut self, ty: &'a ColumnType) -> Result<()> {
        match ty {
            ColumnType::Named(name) => self.text(name),
            ColumnType::Shell(reference) => self.type_name(&reference.schema, &reference.name),
            ColumnType::Base(reference) => {
                self.charge(size_of::<crate::ast::BaseTypeReference>())?;
                self.type_name(&reference.schema, &reference.name)
            }
            ColumnType::Enum(reference) => self.type_name(&reference.schema, &reference.name),
            ColumnType::Composite(reference) => self.type_name(&reference.schema, &reference.name),
            ColumnType::DeclaredRange(reference) | ColumnType::DeclaredMultirange(reference) => {
                self.type_name(&reference.schema, &reference.name)
            }
            ColumnType::Array(element) => self.boxed(element.as_ref(), Node::Type),
            ColumnType::Domain {
                schema,
                name,
                oid: _,
                array_oid: _,
                collation_oid: _,
                base,
            } => {
                self.text(schema)?;
                self.text(name)?;
                self.boxed(base.as_ref(), Node::Type)
            }
            ColumnType::SmallInteger
            | ColumnType::Integer
            | ColumnType::BigInteger
            | ColumnType::Oid
            | ColumnType::Xid
            | ColumnType::CommandId
            | ColumnType::TupleIdentifier
            | ColumnType::LogSequenceNumber
            | ColumnType::Boolean
            | ColumnType::Void
            | ColumnType::Text
            | ColumnType::RefCursor
            | ColumnType::Name
            | ColumnType::Uuid
            | ColumnType::Inet
            | ColumnType::Point
            | ColumnType::JSONPath
            | ColumnType::Varchar(_)
            | ColumnType::Bpchar
            | ColumnType::Character(_)
            | ColumnType::Real
            | ColumnType::DoublePrecision
            | ColumnType::Numeric {
                precision: _,
                scale: _,
            }
            | ColumnType::JSON
            | ColumnType::Xml
            | ColumnType::TSVector
            | ColumnType::TSQuery
            | ColumnType::JSONB
            | ColumnType::Bytea
            | ColumnType::Bit(_)
            | ColumnType::VarBit(_)
            | ColumnType::InternalChar
            | ColumnType::Regproc
            | ColumnType::Regprocedure
            | ColumnType::Regoper
            | ColumnType::Regoperator
            | ColumnType::Regclass
            | ColumnType::Regcollation
            | ColumnType::Regconfig
            | ColumnType::Regdictionary
            | ColumnType::Regnamespace
            | ColumnType::Regrole
            | ColumnType::Regtype
            | ColumnType::PgNodeTree
            | ColumnType::Statistics(_)
            | ColumnType::ACLItem
            | ColumnType::Int2Vector
            | ColumnType::OidVector
            | ColumnType::AnyArray
            | ColumnType::Pseudo(_)
            | ColumnType::Record
            | ColumnType::Date
            | ColumnType::Time
            | ColumnType::TimePrecision(_)
            | ColumnType::TimeTz
            | ColumnType::TimeTzPrecision(_)
            | ColumnType::Timestamp
            | ColumnType::TimestampPrecision(_)
            | ColumnType::TimestampTz
            | ColumnType::TimestampTzPrecision(_)
            | ColumnType::Interval
            | ColumnType::IntervalWithFields {
                fields: _,
                precision: _,
            }
            | ColumnType::Range(_)
            | ColumnType::Multirange(_)
            | ColumnType::Vector(_)
            | ColumnType::Tensor(_) => Ok(()),
        }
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
