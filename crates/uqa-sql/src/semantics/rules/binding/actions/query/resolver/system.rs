//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed attributes of the row targeted by a rewrite rule.

use crate::{
    ast::{Expr, InternalColumnRef},
    plan::copy::SyntaxProduction,
    schema::columns::SystemAttribute,
    semantics::view_rewrite::DeferredOuterRewrite,
    ColumnIdentity, SQLError,
};
use uqa_core::memory::{Produced, ProductionControl};

/// Rewriting precedes storage. INSERT has no original tuple, and an UPDATE
/// assigns only declared columns, leaving both copies of the header identical.
pub(in crate::semantics::rules::binding::actions::query) enum SystemInputs {
    Insert,
    Original(Produced<String>),
    Captured([Option<InternalColumnRef>; SystemAttribute::ROW_ATTRIBUTES.len()]),
}

impl SystemInputs {
    pub(in crate::semantics::rules::binding::actions::query) fn target(
        qualifier: &str,
        rewrite: Option<&DeferredOuterRewrite>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let Some(rewrite) = rewrite else {
            return Ok(Self::Original(control.copy_text(qualifier)?));
        };
        let mut columns = [None; SystemAttribute::ROW_ATTRIBUTES.len()];
        for (column, attribute) in columns.iter_mut().zip(SystemAttribute::ROW_ATTRIBUTES) {
            let identity = ColumnIdentity::from_parts_with_control(
                Some(qualifier),
                attribute.name(),
                control,
            )?;
            *column = rewrite.input_column(&identity);
        }
        Ok(Self::Captured(columns))
    }

    pub(super) fn reserved_bytes(&self) -> usize {
        match self {
            Self::Original(name) => name.reserved_bytes(),
            _ => 0,
        }
    }

    pub(in crate::semantics::rules::binding::actions::query) fn expression(
        &self,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Expr>>, SQLError> {
        let Some((index, attribute)) = SystemAttribute::ROW_ATTRIBUTES
            .into_iter()
            .enumerate()
            .find(|(_, attr)| attr.name() == name)
        else {
            return Ok(None);
        };
        let output = SyntaxProduction::new(*control);
        let expression = match self {
            Self::Insert => Expr::Cast {
                implicit: true,
                expr: output.boxed(Expr::Literal(uqa_core::Value::Null))?,
                ty: output.take(attribute.column_type().catalog_name_with_control(control)?),
            },
            Self::Original(target) => {
                Expr::qualified_column(output.text(target)?, output.text(name)?)
            }
            Self::Captured(columns) => {
                let Some(column) = columns[index] else {
                    return Ok(None);
                };
                Expr::InternalColumn(column)
            }
        };
        Ok(Some(output.finish(expression)?))
    }
}
