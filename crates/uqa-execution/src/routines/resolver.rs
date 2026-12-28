//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Variable resolution for bound PL/pgSQL expressions and statements.

use super::records::RecordVariableDescriptor;
use super::{DatumResolver, PLpgSQLDatum, ResolvedVariable, SQLError, Value, VariableResolver};
use uqa_core::memory::{Produced, ProductionControl};
use uqa_sql::{ast::ColumnType, plpgsql::PLpgSQLVariableReference, SQLParam};

mod owned;
#[cfg(test)]
mod tests;

impl DatumResolver<'_> {
    pub(super) fn parameter_number(
        &self,
        reference: &uqa_sql::plpgsql::PLpgSQLVariableReference,
    ) -> Option<usize> {
        use uqa_sql::plpgsql::PLpgSQLVariableReference;
        match reference {
            PLpgSQLVariableReference::Name(name) => self.lookup(name).map(|index| index + 1),
            PLpgSQLVariableReference::Parameter(index) => Some(*index),
            PLpgSQLVariableReference::Qualified { qualifier, column } => {
                let index = self.lookup(qualifier)?;
                self.datums.iter().position(|datum| matches!(datum,
                    PLpgSQLDatum::RecField { parent, field } if *parent == index && field == column
                )).map(|index| index + 1)
            }
        }
    }

    pub(super) fn lookup(&self, name: &str) -> Option<usize> {
        if let Some(stack) = self.bindings.get(name) {
            return stack.last().copied();
        }
        let lower = name.to_ascii_lowercase();
        if lower != name {
            if let Some(stack) = self.bindings.get(&lower) {
                return stack.last().copied();
            }
        }
        None
    }

    pub(super) fn datum_type(&self, index: usize) -> Result<Option<ColumnType>, SQLError> {
        if let Some(ty) = self.case_operand_type(index) {
            return Ok(ty.clone());
        }
        Ok(match &self.datums[index] {
            PLpgSQLDatum::Var(variable) => match self.descriptions {
                Some(descriptions) => descriptions.description.datum_type(
                    index,
                    &variable.type_name,
                    descriptions.environment,
                )?,
                None => self.types.catalog_column_type(&variable.type_name),
            }
            .filter(|ty| !matches!(ty, ColumnType::AnyArray | ColumnType::Record)),
            PLpgSQLDatum::RecField { parent, field } => self.record_field_type(*parent, field),
            PLpgSQLDatum::Rec {
                declared_type_oid, ..
            } => Some(
                self.record_type_with_control(
                    index,
                    *declared_type_oid,
                    &ProductionControl::uncontrolled(),
                )?
                .into_uncontrolled()
                .expect("ordinary record type"),
            ),
            PLpgSQLDatum::Row { .. } => None,
        })
    }

    fn record_type_with_control(
        &self,
        index: usize,
        declared: Option<u32>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<ColumnType>, SQLError> {
        let oid = declared
            .or_else(|| {
                self.record_descriptors
                    .get(&index)
                    .and_then(RecordVariableDescriptor::type_oid)
            })
            .or_else(|| match &self.values[index] {
                Value::Datum(datum) => Some(datum.type_oid()),
                Value::Record(record) => record.type_oid(),
                _ => None,
            })
            .unwrap_or(uqa_sql::catalog::operators::OperandType::Record as u32);
        uqa_sql::expr::type_by_oid_with_control(
            oid,
            Some(&uqa_sql::expr::EngineValueCatalog(self.types)),
            control,
        )
    }

    fn case_operand_type(&self, index: usize) -> Option<&Option<ColumnType>> {
        self.case_operand
            .filter(|(operand, _)| *operand == index)
            .map(|(_, ty)| ty)
    }

    fn record_field_type(&self, parent: usize, field: &str) -> Option<ColumnType> {
        let descriptor = self.record_descriptors.get(&parent)?;
        descriptor
            .schema
            .column_type(descriptor.field_index(field)?)
            .cloned()
    }

    fn resolved_record_field(
        &self,
        parent: usize,
        field: &str,
    ) -> Result<Option<TypedVariable>, SQLError> {
        Ok(self
            .select_record_field(parent, field, &ProductionControl::uncontrolled())?
            .map(RecordField::into_variable))
    }

    fn resolved_datum(&self, index: usize) -> Result<TypedVariable, SQLError> {
        if let PLpgSQLDatum::RecField { parent, field } = &self.datums[index] {
            return Ok(self
                .resolved_record_field(*parent, field)?
                .unwrap_or(TypedVariable {
                    value: Value::Null,
                    ty: None,
                    collation_oid: None,
                }));
        }
        let ty = self.datum_type(index)?;
        Ok(TypedVariable {
            collation_oid: self.datums[index].collation_oid(ty.as_ref(), self.input_collation),
            value: self.values[index].clone(),
            ty,
        })
    }

    fn resolve_typed_name(&self, name: &str) -> Result<Option<TypedVariable>, SQLError> {
        self.lookup(name)
            .map(|index| self.resolved_datum(index))
            .transpose()
    }

    fn resolve_typed_qualified(
        &self,
        qualifier: &str,
        column: &str,
    ) -> Result<Option<TypedVariable>, SQLError> {
        let Some(idx) = self.lookup(qualifier) else {
            return Ok(None);
        };
        Ok(self
            .qualified_record_field(idx, column, &ProductionControl::uncontrolled())?
            .map(RecordField::into_variable))
    }

    fn resolve_typed_param(&self, index: usize) -> Result<Option<TypedVariable>, SQLError> {
        if index >= 1 && index <= self.param_count {
            Ok(Some(self.resolved_datum(index - 1)?))
        } else {
            Ok(None)
        }
    }
}

struct RecordField<'a> {
    value: Produced<Value>,
    ty: Option<&'a ColumnType>,
    collation_oid: Option<u32>,
}

impl RecordField<'_> {
    fn into_variable(self) -> TypedVariable {
        TypedVariable {
            value: self
                .value
                .into_uncontrolled()
                .expect("ordinary record field"),
            ty: self.ty.cloned(),
            collation_oid: self.collation_oid,
        }
    }

    fn into_input(
        self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<uqa_sql::plpgsql::PLpgSQLInput>, SQLError> {
        let ty = self
            .ty
            .map(|ty| ty.clone_with_control(control))
            .transpose()?;
        uqa_sql::plpgsql::PLpgSQLInput::from_parts(self.value, ty, self.collation_oid, control)
    }
}

struct TypedVariable {
    value: Value,
    ty: Option<ColumnType>,
    collation_oid: Option<u32>,
}

impl TypedVariable {
    fn into_legacy(self) -> ResolvedVariable {
        ResolvedVariable {
            value: self.value,
            declared_type: self.ty.map(|ty| ty.catalog_name()),
            collation_oid: self.collation_oid,
        }
    }

    fn into_parameter(self) -> SQLParam {
        match self.ty {
            Some(ty) => SQLParam::typed_scalar(self.value, ty),
            None => SQLParam::scalar(self.value),
        }
    }
}

impl VariableResolver for DatumResolver<'_> {
    fn resolve_input_with_control(
        &mut self,
        reference: &PLpgSQLVariableReference,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::plpgsql::PLpgSQLInput>>, SQLError> {
        self.resolve_owned_input(reference, control)
    }

    fn parameter_type(&self, name: &str) -> Option<ColumnType> {
        self.types.catalog_column_type(name)
    }

    fn resolve_parameter(
        &mut self,
        reference: &PLpgSQLVariableReference,
    ) -> Result<Option<SQLParam>, SQLError> {
        let value = match reference {
            PLpgSQLVariableReference::Name(name) => self.resolve_typed_name(name),
            PLpgSQLVariableReference::Qualified { qualifier, column } => {
                self.resolve_typed_qualified(qualifier, column)
            }
            PLpgSQLVariableReference::Parameter(index) => self.resolve_typed_param(*index),
        }?;
        Ok(value.map(TypedVariable::into_parameter))
    }

    fn resolve_name(&mut self, name: &str) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(self
            .resolve_typed_name(name)?
            .map(TypedVariable::into_legacy))
    }

    fn resolve_qualified(
        &mut self,
        qualifier: &str,
        column: &str,
    ) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(self
            .resolve_typed_qualified(qualifier, column)?
            .map(TypedVariable::into_legacy))
    }

    fn resolve_param(&mut self, index: usize) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(self
            .resolve_typed_param(index)?
            .map(TypedVariable::into_legacy))
    }
}
