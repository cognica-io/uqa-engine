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

/// A document address can name an absent row. An index hit must name a stored row.
pub(crate) enum ScalarCandidates {
    Keys(SelectedIds),
    Index(SelectedIds),
}

pub(crate) fn column_position(expr: &ScalarExpr, schema: &crate::RowSchema) -> Option<usize> {
    match expr {
        ScalarExpr::QualifiedColumn { qualifier, column } => {
            schema.qualified_position(qualifier, column.as_str())
        }
        ScalarExpr::Column(column) => schema.unqualified_position(column.as_str()),
        _ => None,
    }
}

pub(crate) fn column_domain(
    schema: &crate::RowSchema,
    position: usize,
) -> Option<uqa_sql::catalog::index::lookup::EqualityDomain> {
    uqa_sql::catalog::index::lookup::EqualityDomain::of(
        schema.column_type(position)?,
        schema.column_collation(position),
    )
}

pub(crate) fn column_equality(
    qualifier: &str,
    column: &str,
    value: &uqa_core::Value,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_sql::plan::OwnedScalarExpr, SQLError> {
    use uqa_sql::plan::OwnedScalarExpr;
    let field = OwnedScalarExpr::column(
        control.copy_text(column)?,
        Some(control.copy_text(qualifier)?),
        control,
    )?;
    let key = OwnedScalarExpr::literal(control.copy_value(value)?, control)?;
    Ok(OwnedScalarExpr::binary(
        uqa_sql::ast::BinaryOp::Equal,
        field,
        key,
        control,
    )?)
}

impl IndexCandidates<'_> {
    /// Mutation targets use stored names. A mapped integer primary key can supply identities without opening an accelerator.
    pub(crate) fn target_ids(
        &self,
        filter: &ScalarExpr,
        maps_integer_keys: bool,
    ) -> Result<Option<ScalarCandidates>, SQLError> {
        use super::key_candidates::{key_selection, IdentityColumns};
        if let Some((keys, source)) = key_selection(
            filter,
            self.params,
            IdentityColumns::new(self.columns, maps_integer_keys, |name| name),
        ) {
            let ids =
                SelectedIds::from_sorted(keys, self.bytes, self.cancellation)?.with_source(source);
            return Ok(Some(ScalarCandidates::Keys(ids)));
        }
        Ok(self.select(filter)?.map(ScalarCandidates::Index))
    }

    pub(crate) fn probe(
        &self,
        probe: &crate::catalog::index::physical::EqualityProbe,
    ) -> Result<Option<SelectedIds>, SQLError> {
        // A private version may have changed any component. The column reader reconciles its cached matches and masks before the full predicate runs.
        if probe.physical.is_some()
            && !(self.command_visible
                && self
                    .reads
                    .command_overlay_changes(self.table)?
                    .as_ref()
                    .is_some_and(crate::query::document_changes::DocumentChanges::has_changes))
        {
            let mut accepted = false;
            let ids = SelectedIds::capture_visit(self.bytes, self.cancellation, |visit| {
                accepted = self.reads.visit_equality_key(self.table, probe, visit)?;
                Ok(())
            })?;
            if accepted {
                return Ok(Some(ids.with_source(
                    crate::cumulative::access::ScanSource::index(probe.owner),
                )));
            }
            if !ids.is_empty() {
                return Err(SQLError::Internal(
                    "declined equality lookup returned candidates".into(),
                ));
            }
        }
        capture::capture(self, &probe.field, &probe.predicate)
    }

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
