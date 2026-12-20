//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Array syntax retains absent endpoints independently of nullable SQL values.

use serde::{Deserialize, Serialize};

use super::FunctionDispatch;
use crate::SQLError;

/// `PostgreSQL`'s admitted array-subscript rank, checked after input analysis.
pub const MAX_ARRAY_SUBSCRIPT_DIMENSIONS: usize = uqa_core::ArrayValue::MAX_DIMENSIONS;

/// Validate a `PostgreSQL` array's rank when parsing, constructing or accessing it.
pub fn validate_array_dimensions(rank: usize) -> Result<(), SQLError> {
    if rank > MAX_ARRAY_SUBSCRIPT_DIMENSIONS {
        return Err(SQLError::Routine{
            sqlstate:"54000".into(),
            message:format!("number of array dimensions ({rank}) exceeds the maximum allowed ({MAX_ARRAY_SUBSCRIPT_DIMENSIONS})"),
        });
    }
    Ok(())
}

/// Only absent syntax sets a bit. A supplied NULL is an ordinary bound expression.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArraySliceBounds {
    omitted_lower: u8,
    omitted_upper: u8,
}

impl ArraySliceBounds {
    /// Preserve both native masks, including unused stored positions, without reinterpreting syntax.
    pub(crate) const fn stored_masks(self) -> [u8; 2] {
        let Self {
            omitted_lower,
            omitted_upper,
        } = self;
        [omitted_lower, omitted_upper]
    }
    pub(crate) const fn from_stored_masks([omitted_lower, omitted_upper]: [u8; 2]) -> Self {
        Self {
            omitted_lower,
            omitted_upper,
        }
    }

    pub fn omit(&mut self, dimension: usize, lower: bool, upper: bool) {
        // An excessive rank must reach ordered type analysis before its rank error.
        if dimension < MAX_ARRAY_SUBSCRIPT_DIMENSIONS {
            self.omitted_lower |= u8::from(lower) << dimension;
            self.omitted_upper |= u8::from(upper) << dimension;
        }
    }

    #[must_use]
    pub fn is_omitted(self, dimension: usize, lower: bool) -> bool {
        let bits = if lower {
            self.omitted_lower
        } else {
            self.omitted_upper
        };
        dimension < MAX_ARRAY_SUBSCRIPT_DIMENSIONS && bits & (1 << dimension) != 0
    }
}

/// Borrowed argument positions shared by analysis, evaluation and reconstruction.
#[derive(Debug, Clone, Copy)]
pub struct ArrayAccess {
    dimensions: usize,
    bounds: Option<ArraySliceBounds>,
}

impl ArrayAccess {
    /// Legacy slice plans use a bare NULL node for omitted syntax; typed and computed NULLs remain supplied expressions. Their original source SQL was not persisted.
    pub fn from_dispatch(
        dispatch: FunctionDispatch,
        arguments: usize,
        is_bare_null: impl Fn(usize) -> bool,
    ) -> Option<Result<Self, SQLError>> {
        let slice = match dispatch {
            FunctionDispatch::ArraySubscripts => false,
            FunctionDispatch::ArraySlices | FunctionDispatch::ArraySlicesWithBounds(_) => true,
            _ => return None,
        };
        Some((|| {
            let dimensions = index_dimensions(arguments, slice)
                .map_err(|message| SQLError::Internal(message.into()))?;
            let bounds = if slice {
                let bounds = if let FunctionDispatch::ArraySlicesWithBounds(bounds) = dispatch {
                    bounds
                } else {
                    omitted_slice_bounds(dimensions, is_bare_null)
                };
                Some(bounds)
            } else {
                None
            };
            Ok(Self { dimensions, bounds })
        })())
    }

    pub(crate) fn legacy_slice_bounds(
        arguments: usize,
        is_bare_null: impl Fn(usize) -> bool,
    ) -> Option<ArraySliceBounds> {
        Some(omitted_slice_bounds(
            index_dimensions(arguments, true).ok()?,
            is_bare_null,
        ))
    }

    pub fn validate_dimensions(self) -> Result<(), SQLError> {
        validate_array_dimensions(self.dimensions)
    }

    #[must_use]
    pub const fn slice_bounds(self) -> Option<ArraySliceBounds> {
        self.bounds
    }

    #[must_use]
    pub const fn bound_count(self) -> usize {
        self.dimensions * if self.bounds.is_some() { 2 } else { 1 }
    }

    #[must_use]
    pub fn is_omitted(self, argument: usize) -> bool {
        argument > 0
            && self
                .bounds
                .is_some_and(|bounds| bounds.is_omitted((argument - 1) / 2, argument % 2 == 1))
    }

    /// Execution visits all upper bounds, then all lower bounds. Analysis retains written lower/upper order instead.
    pub fn evaluation_order(self) -> impl Iterator<Item = usize> {
        (0..self.bound_count())
            .map(move |position| {
                if self.bounds.is_none() {
                    position + 1
                } else if position < self.dimensions {
                    position * 2 + 2
                } else {
                    (position - self.dimensions) * 2 + 1
                }
            })
            .filter(move |position| !self.is_omitted(*position))
    }
}

fn index_dimensions(arguments: usize, slice: bool) -> Result<usize, &'static str> {
    let count = arguments
        .checked_sub(1)
        .filter(|count| *count > 0)
        .ok_or("array access has no index")?;
    if slice && !count.is_multiple_of(2) {
        return Err("array slice has an incomplete bound pair");
    }
    Ok(if slice { count / 2 } else { count })
}

fn omitted_slice_bounds(
    dimensions: usize,
    is_bare_null: impl Fn(usize) -> bool,
) -> ArraySliceBounds {
    let mut bounds = ArraySliceBounds::default();
    for dimension in 0..dimensions.min(MAX_ARRAY_SUBSCRIPT_DIMENSIONS) {
        bounds.omit(
            dimension,
            is_bare_null(1 + dimension * 2),
            is_bare_null(2 + dimension * 2),
        );
    }
    bounds
}
