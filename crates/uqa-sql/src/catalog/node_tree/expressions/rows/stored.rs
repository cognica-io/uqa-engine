//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored constructors retain definition-time width and selected field conversions.

use super::{node_list, values, ColumnType, Encoder, Expr, Field, Node, SQLError, TypedNode};
use crate::ast::CompositeRowBinding;
use crate::catalog::type_metadata::pg_type_oid;
use pg_query::protobuf::CoercionForm;
use uqa_core::Value;

impl Encoder<'_> {
    pub(in super::super) fn stored_row(
        &self,
        items: &[Expr],
        binding: &CompositeRowBinding,
    ) -> Result<TypedNode, SQLError> {
        let ty = self.resolve_type(&binding.ty)?;
        if !matches!(ty, ColumnType::Composite(_)) {
            return Err(super::super::super::invalid(
                "stored ROW type is not composite",
            ));
        }
        let layout = binding.layout.ok_or_else(|| {
            super::super::super::invalid("stored ROW has no definition-time layout")
        })?;
        let fields = self.stored_row_fields(items, binding)?;
        Ok(TypedNode {
            node: Node::new(
                "ROWEXPR",
                [
                    (
                        "args",
                        node_list(fields.into_iter().map(|value| value.node.into()).collect()),
                    ),
                    ("row_typeid", pg_type_oid(&ty).into()),
                    (
                        "row_format",
                        super::super::coercion::cast_form(layout.implicit).into(),
                    ),
                    ("colnames", Field::Null),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(ty),
        })
    }

    pub(super) fn stored_row_fields(
        &self,
        items: &[Expr],
        binding: &CompositeRowBinding,
    ) -> Result<Vec<TypedNode>, SQLError> {
        let invalid = super::super::super::invalid;
        let width = binding
            .physical_width(items.len())
            .ok_or_else(|| invalid("invalid stored ROW layout"))?;
        let types = binding
            .argument_types
            .as_ref()
            .ok_or_else(|| invalid("stored ROW has no admitted field types"))?;
        if types.len() != items.len() {
            return Err(invalid("invalid stored ROW layout"));
        }
        let arguments = binding
            .attributes
            .iter()
            .copied()
            .zip(items.iter().zip(types));
        let arguments = crate::expr::composites::physical_row_fields(width, arguments);
        let mut fields = Vec::with_capacity(arguments.len());
        for argument in arguments {
            let Some((expression, ty)) = argument else {
                fields.push(Self::dropped_row_field()?);
                continue;
            };
            let value = match expression {
                Expr::Cast {
                    expr,
                    ty,
                    implicit: true,
                } => self.row_field(expr, &self.resolve_type(ty)?)?,
                _ => self.encode(expression, None)?,
            };
            fields.push(Self::coerce(value, ty, CoercionForm::CoerceImplicitCast)?);
        }
        Ok(fields)
    }

    pub(super) fn dropped_row_field() -> Result<TypedNode, SQLError> {
        let ty = crate::expr::composites::DROPPED_ROW_FIELD_TYPE;
        Ok(TypedNode {
            node: values::constant(&Value::Null, &ty)?,
            ty: Some(ty),
        })
    }
}
