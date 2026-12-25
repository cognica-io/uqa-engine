//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Adapt analyzed SQL and declared columns to the shared row descriptor.
use super::{
    ColumnDeclaration, FixedRecordOutput, InputReference, ScalarTypeSchema, SchemaExpression,
    SetResult,
};
use crate::{ast::ColumnDef, ColumnType, RowSchema, ScalarExpr};

impl ColumnDeclaration for ColumnDef {
    fn column_metadata(&self) -> (&str, &ColumnType, Option<u32>) {
        (&self.name, &self.ty, self.collation_oid)
    }
}

impl SchemaExpression for ScalarExpr {
    fn input_reference(&self) -> Option<InputReference<'_>> {
        Some(match self {
            Self::Column(name) => InputReference::Column(name),
            Self::QualifiedColumn { qualifier, column } => {
                InputReference::QualifiedColumn { qualifier, column }
            }
            Self::InternalColumn(column) => InputReference::InternalColumn(*column),
            Self::Position(position) => InputReference::Position(*position),
            Self::Star => InputReference::Star,
            Self::QualifiedStar(name) => InputReference::QualifiedStar(name),
            _ => return None,
        })
    }
    fn uncollated(&self) -> &Self {
        let mut reference = self;
        while let Self::Collated { expr, .. } = reference {
            reference = expr;
        }
        reference
    }
    fn input_collation(&self, schema: &RowSchema) -> Option<u32> {
        ScalarTypeSchema::input_collation(schema, self)
    }
}

impl SetResult for crate::semantics::sets::SetFunctionCall {
    fn fixed_record(&self) -> Option<FixedRecordOutput> {
        crate::semantics::fixed_record_for_call(&self.name, self.binding.as_ref())
    }
}

/// SQL set-operation collation resolution for shared row descriptors.
pub trait SetColumnCollation {
    /// Derive a set column from two materialized inputs. An analyzed SQL set already owns the result of merging explicit and implicit expressions.
    fn common_column_collation(
        &self,
        other: &Self,
        position: usize,
        target: Option<&ColumnType>,
        allow_indeterminate: bool,
        catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    ) -> Result<Option<u32>, crate::SQLError>;
}

impl SetColumnCollation for RowSchema {
    fn common_column_collation(
        &self,
        other: &Self,
        position: usize,
        target: Option<&ColumnType>,
        allow_indeterminate: bool,
        catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    ) -> Result<Option<u32>, crate::SQLError> {
        use crate::catalog::collations::derivation::Derivation;
        let Some(target) = target else {
            return Ok(None);
        };
        let input = |source: &Self| {
            let ty = source.column_type(position);
            Derivation::column(source.column_collation(position).unwrap_or_default(), ty)
                .coerce(ty, target)
        };
        let oid = input(self)
            .combine(input(other))
            .common_oid(allow_indeterminate, catalog)?;
        Ok(Some(
            u32::try_from(oid).expect("selected collation identity"),
        ))
    }
}
