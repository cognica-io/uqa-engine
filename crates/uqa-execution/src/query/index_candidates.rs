//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar access candidates preserve the whole residual predicate and source column mapping.

use super::indexed_filter::QueryIndexRead;
use uqa_core::CancellationToken;
use uqa_sql::{
    ast::ColumnDef,
    retrieval::{RetrievalConstants, RetrievalExpr},
    SQLError, SQLParam, ScalarExpr,
};

mod capture;
mod ids;
pub(crate) use capture::capture_predicate;
pub use ids::{SelectedIdCursor, SelectedIds};

pub(crate) struct IndexCandidates<'a> {
    pub reads: &'a dyn QueryIndexRead,
    pub table: &'a str,
    pub columns: &'a [ColumnDef],
    /// The source's visible name for a stored column, including a column alias.
    pub visible: &'a dyn Fn(&str) -> String,
    pub params: &'a [SQLParam],
    pub command_visible: bool,
    pub cancellation: &'a CancellationToken,
    pub bytes: usize,
}

impl IndexCandidates<'_> {
    pub(crate) fn select(&self, filter: &ScalarExpr) -> Result<Option<SelectedIds>, SQLError> {
        self.select_with(filter, &|tree| self.select_tree(tree))
    }

    pub(crate) fn select_with<T>(
        &self,
        filter: &ScalarExpr,
        select: &impl Fn(&RetrievalExpr) -> Result<Option<T>, SQLError>,
    ) -> Result<Option<T>, SQLError> {
        self.cancellation.check()?;
        let constants = RetrievalConstants {
            params: self.params,
            evaluate: &|expression, params| {
                if !uqa_sql::semantics::mutation_inputs::expr_is_row_independent(expression) {
                    return Err(SQLError::Internal("nonconstant index bound".into()));
                }
                crate::eval_scalar(expression, &crate::ScalarEvalContext::new(None, params))
            },
            stores: &|name| {
                self.columns
                    .iter()
                    .any(|column| (self.visible)(&column.name) == name)
            },
        };
        if let ScalarExpr::And(parts) = filter {
            // Lower paired bounds together even if another term needs the residual filter.
            // A single answerable conjunct bounds the scan. The complete predicate still runs.
            for part in uqa_sql::retrieval::conjuncts(parts, &constants) {
                use uqa_sql::retrieval::Conjunct;
                let selected = match part {
                    Conjunct::Range(tree) => select(&tree)?,
                    Conjunct::Part(part) => self.select_with(part, select)?,
                };
                if selected.is_some() {
                    return Ok(selected);
                }
            }
            return Ok(None);
        }
        let lowered = uqa_sql::retrieval::lower_where(filter, &constants);
        match lowered {
            Some(tree) => select(&tree),
            None => Ok(None),
        }
    }

    fn select_tree(&self, tree: &RetrievalExpr) -> Result<Option<SelectedIds>, SQLError> {
        match tree {
            RetrievalExpr::Filter {
                field,
                predicate,
                source: None,
            } => {
                let Some(column) = self
                    .columns
                    .iter()
                    .find(|column| (self.visible)(&column.name) == *field)
                else {
                    return Ok(None);
                };
                capture::capture(self, &column.name, predicate)
            }
            RetrievalExpr::Union(branches) => {
                // An unindexed disjunct can contribute rows outside every indexed branch. Keep at most one branch alongside the union while capturing its complete support.
                let branch = Self {
                    bytes: self.bytes / 2,
                    ..*self
                };
                let mut union =
                    ids::IdentityBuilder::new(self.bytes - branch.bytes, self.cancellation);
                let mut inputs = crate::cumulative::access::BitmapInputs::default();
                for tree in branches {
                    let Some(selected) = branch.select_tree(tree)? else {
                        return Ok(None);
                    };
                    inputs.include(&selected.source, selected.len())?;
                    for id in selected.cursor() {
                        union.push(id?)?;
                    }
                }
                union
                    .finish(true)
                    .map(|ids| Some(ids.with_source(inputs.source())))
            }
            RetrievalExpr::Intersect(branches) => {
                for tree in branches {
                    if let Some(ids) = self.select_tree(tree)? {
                        return Ok(Some(ids));
                    }
                }
                Ok(None)
            }
            RetrievalExpr::Empty => {
                SelectedIds::from_sorted(Vec::new(), self.bytes, self.cancellation).map(Some)
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests;
