//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Operator syntax shared by arrays, ranges and JSONB. The parser's internal
//! labels round-trip through one declaration, including older stored expressions.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CollectionOperator {
    Overlap,
    Contains,
    ContainedBy,
}

impl CollectionOperator {
    const ALL: [Self; 3] = [Self::Overlap, Self::Contains, Self::ContainedBy];

    pub(crate) fn from_symbol(symbol: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|op| op.symbol() == symbol)
    }

    pub(crate) fn from_label(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|op| op.label() == label)
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Overlap => "array_overlap",
            Self::Contains => "contains_op",
            Self::ContainedBy => "contained_by_op",
        }
    }

    pub(crate) const fn symbol(self) -> &'static str {
        match self {
            Self::Overlap => "&&",
            Self::Contains => "@>",
            Self::ContainedBy => "<@",
        }
    }

    pub(crate) const fn range(self) -> crate::ast::RangeFunctionOperation {
        use crate::ast::RangeFunctionOperation;
        match self {
            Self::Overlap => RangeFunctionOperation::Overlap,
            Self::Contains => RangeFunctionOperation::Contains,
            Self::ContainedBy => RangeFunctionOperation::ContainedBy,
        }
    }
}
