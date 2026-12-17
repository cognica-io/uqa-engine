//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lower the selected cast procedure with its declared typmod and explicitness arguments.

use crate::{
    ast::{CastContext, FunctionBinding},
    catalog::type_metadata::pg_type_modifier,
    plan::OwnedScalarExpr,
    ColumnType, SQLError,
};
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};

/// The second argument is the destination typmod and the third distinguishes explicit syntax.
#[derive(Clone, Copy)]
pub(crate) struct CastArguments {
    arity: usize,
    modifier: i64,
    explicit: bool,
}

impl CastArguments {
    pub(crate) fn new(arity: usize, target: &ColumnType, context: CastContext) -> Self {
        Self {
            arity,
            modifier: pg_type_modifier(target),
            explicit: context == CastContext::Explicit,
        }
    }

    pub(super) fn types(source: ColumnType) -> [Option<ColumnType>; 3] {
        [
            Some(source),
            Some(ColumnType::Integer),
            Some(ColumnType::Boolean),
        ]
    }

    pub(crate) fn values(self) -> impl Iterator<Item = Value> {
        [Value::Int(self.modifier), Value::Bool(self.explicit)]
            .into_iter()
            .take(self.arity - 1)
    }

    pub(crate) fn owned(
        self,
        first: OwnedScalarExpr,
        control: &ProductionControl<'_>,
    ) -> Result<impl ExactSizeIterator<Item = OwnedScalarExpr>, SQLError> {
        let mut arguments = [Some(first), None, None];
        for (slot, value) in arguments[1..].iter_mut().zip(self.values()) {
            *slot = Some(OwnedScalarExpr::literal(
                control.finish(value, control.empty_reservation())?,
                control,
            )?);
        }
        Ok(arguments
            .into_iter()
            .take(self.arity)
            .map(|item| item.expect("declared cast argument")))
    }
}

pub(crate) struct SelectedCast {
    pub(crate) binding: Produced<FunctionBinding>,
    pub(crate) arguments: CastArguments,
}
