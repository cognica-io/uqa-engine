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

    /// A bound call is identified by its operation, even if the renderer changes its label.
    pub(crate) fn from_call(
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
    ) -> Option<Self> {
        use crate::ast::{FunctionDispatch, RangeFunctionOperation as Range};
        let Some(binding) = binding else {
            return Self::from_label(name);
        };
        if let Some(syntax) = binding.scalar_operator() {
            return syntax.collection();
        }
        if binding.is_range_predicate_call() {
            return None;
        }
        match binding.dispatch? {
            FunctionDispatch::Range { operation, .. }
            | FunctionDispatch::DeclaredRange { operation, .. } => match operation {
                Range::Contains | Range::ContainsElement => Some(Self::Contains),
                Range::ContainedBy | Range::ElementContainedBy => Some(Self::ContainedBy),
                Range::Overlap => Some(Self::Overlap),
                _ => None,
            },
            _ => None,
        }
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
