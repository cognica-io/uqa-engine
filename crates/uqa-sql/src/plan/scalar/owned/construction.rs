//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar containers admit their own allocation without merging the independently movable children.

use super::{
    generated::{children_from, finish, lowering_with_workspace},
    OwnedScalarExpr, Result, ScalarExpr, ScalarMemory,
};
use crate::{
    plan::scalar::resources::{input::Work, Lowering},
    schema::retention::CatalogRetentionError,
};
use uqa_core::{memory::ProductionControl, Value};

impl OwnedScalarExpr {
    /// Move a bound constructor's field expressions into the physical positions compared by a quantified sublink.
    pub(crate) fn into_comparison_fields(
        mut self,
        control: &ProductionControl<'_>,
    ) -> std::result::Result<Self, crate::SQLError> {
        use crate::expr::composites::{physical_row_fields, DROPPED_ROW_FIELD_TYPE};
        let ScalarExpr::CompositeRow { binding, items, .. } = &mut self.expression else {
            return Ok(self);
        };
        let width = binding
            .physical_width(items.len())
            .ok_or_else(|| crate::SQLError::Internal("invalid stored ROW layout".into()))?;
        if usize::try_from(width) == Ok(items.len()) {
            return Ok(Self::row(self.into_children(), control)?);
        }
        let attributes = std::mem::take(&mut binding.attributes);
        let positions = attributes
            .into_iter()
            .enumerate()
            .map(|(index, number)| (number, index));
        let mut fields = crate::production::Buffer::new(control);
        for slot in physical_row_fields(width, positions) {
            let field = if let Some(index) = slot {
                self.take_child(index)
            } else {
                Self::typed_literal(
                    control.copy_value(&Value::Null)?,
                    DROPPED_ROW_FIELD_TYPE.catalog_name_with_control(control)?,
                    Some(DROPPED_ROW_FIELD_TYPE.clone_with_control(control)?),
                    None,
                    None,
                    control,
                )?
            };
            fields.push(field, control)?;
        }
        Ok(Self::row(fields.into_iter(), control)?)
    }

    /// Construct an unbound typed NULL, admitting the declared type name before copying it. This storage constructor performs no type resolution or value evaluation.
    pub fn typed_null(ty: &str, control: &ProductionControl<'_>) -> Result<Self> {
        let (ty, memory) = control.copy_text(ty)?.into_parts();
        let output = Self {
            expression: ScalarExpr::TypedLiteral {
                value: Value::Null,
                ty,
                bound_type: None,
                collation_oid: None,
                composite_source: None,
                parameter_index: None,
            },
            memory: memory.map(ScalarMemory::new),
        };
        control.check()?;
        Ok(output)
    }

    /// Build AND or OR from already owned children. The destination vector and ownership metadata reserve before allocation; input payloads move without copying or changing their allowance.
    pub fn boolean(
        children: impl ExactSizeIterator<Item = Self>,
        conjunction: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Self> {
        Self::boolean_with_workspace(children, conjunction, control, control)
    }

    /// Charge the new boolean container to the operation while preserving its children's storage domain.
    pub fn boolean_with_workspace(
        children: impl ExactSizeIterator<Item = Self>,
        conjunction: bool,
        storage: &ProductionControl<'_>,
        workspace: &ProductionControl<'_>,
    ) -> Result<Self> {
        crate::catalog::work::inline(Self::boolean_from(
            children,
            conjunction,
            storage,
            workspace,
            &mut (),
        ))
    }

    pub(crate) async fn boolean_from<W: Work>(
        children: impl ExactSizeIterator<Item = Self>,
        conjunction: bool,
        storage: &ProductionControl<'_>,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> std::result::Result<Self, W::Error>
    where
        W::Error: From<CatalogRetentionError>,
    {
        control.check()?;
        let mut lowering = lowering_with_workspace(storage, control);
        let items = children_from(&mut lowering, children, work).await?;
        let expression = if conjunction {
            ScalarExpr::And(items.take())
        } else {
            ScalarExpr::Or(items.take())
        };
        Ok(finish(expression, lowering, control)?)
    }

    pub(in crate::plan::scalar) fn attach_child(
        lowering: &mut Lowering<'_>,
        child: Self,
    ) -> Result<ScalarExpr> {
        let storage = if lowering.owned_children.is_some() {
            lowering.production()
        } else {
            ProductionControl::uncontrolled()
        };
        child.assert_owner(&storage);
        lowering.check()?;
        if let Some(children) = &mut lowering.owned_children {
            children.reserve_children(1)?;
        }
        let (expression, memory) = child.into_rewrite_parts();
        if let Some(children) = &mut lowering.owned_children {
            children
                .push_child(memory)
                .expect("scalar child slot was admitted");
        }
        Ok(expression)
    }
}
