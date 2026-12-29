//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Classify immutable document projection metadata before row production.

use crate::ProjectedValueSlot;
use uqa_sql::ast::ColumnDef;

impl super::ScoredDocumentSource {
    /// Read the stored header with its row when a downstream consumer observes the complete tuple.
    pub(in crate::query) fn with_tuple_header_projection(
        mut self,
        projection: crate::query::document_projection::TupleHeaderProjection,
    ) -> Self {
        self.tuple_header_projection =
            projection.for_columns(self.schema.columns(), &self.column_definitions);
        self
    }

    pub(super) fn requires_materialization(&self) -> bool {
        self.projection_properties.requires_materialization
            || self.tuple_header_projection.retains_header()
    }
}

pub(super) struct ProjectionProperties {
    pub(super) requires_materialization: bool,
    pub(super) identity: bool,
}

impl ProjectionProperties {
    #[inline]
    pub(super) fn row<'schema, 'row>(
        &self,
        schema: &'schema crate::RowSchema,
        slots: &'schema [ProjectedValueSlot],
        fields: &'row [&'row uqa_core::Value],
        extras: &'row [Option<uqa_core::Value>],
    ) -> crate::ProjectedRow<'schema, 'row> {
        if self.identity && fields.len() == schema.len() {
            crate::ProjectedRow::from_fields(schema, fields)
        } else {
            crate::ProjectedRow::new(schema, slots, fields, extras)
        }
    }

    #[inline]
    pub(super) fn shared_row(
        &self,
        slots: &[ProjectedValueSlot],
        metadata: &mut super::ProjectedMetadata,
        doc_id: uqa_core::DocId,
        appended: uqa_sql::plan::source_projection::RelationMetadataProjection,
        shared: uqa_storage::document_store::SharedDocumentRow,
    ) -> crate::ExecResult<crate::PhysicalRow> {
        let source = crate::PhysicalRow::from_document_row(shared);
        if self.identity && appended.is_empty() {
            return Ok(source);
        }
        let extras = metadata.for_row(doc_id, 0.0)?;
        let row = source.project_with_values(slots.iter().map(|slot| {
            match slot {
                ProjectedValueSlot::Field(index) => crate::RowProjectionValue::InputSlot(*index),
                ProjectedValueSlot::Extra(index) => crate::RowProjectionValue::Owned(
                    extras
                        .get(*index)
                        .and_then(Option::as_ref)
                        .cloned()
                        .unwrap_or(uqa_core::Value::Null),
                ),
                ProjectedValueSlot::Missing => {
                    crate::RowProjectionValue::Owned(uqa_core::Value::Null)
                }
            }
        }));
        Ok(crate::query::shared_rows::append_metadata(
            row, appended, doc_id, 0.0,
        )?)
    }

    pub(super) fn new(
        definitions: &[ColumnDef],
        fields: &[String],
        slots: &[ProjectedValueSlot],
    ) -> Self {
        Self {
            requires_materialization: requires_materialization(definitions, fields),
            identity: is_identity(slots),
        }
    }
}

fn requires_materialization(definitions: &[ColumnDef], fields: &[String]) -> bool {
    #[cfg(test)]
    INSPECTIONS.with(|counts| counts.set((counts.get().0 + 1, counts.get().1)));
    crate::query::generated::projection_contains_virtual_generated_column(definitions, fields)
        || crate::query::document_projection::projections_use_tuple_metadata(fields, definitions)
}

fn is_identity(slots: &[ProjectedValueSlot]) -> bool {
    slots.iter().enumerate().all(|(expected, slot)| {
        #[cfg(test)]
        INSPECTIONS.with(|counts| counts.set((counts.get().0, counts.get().1 + 1)));
        matches!(slot, ProjectedValueSlot::Field(actual) if *actual == expected)
    })
}

#[cfg(test)]
thread_local! {
    static INSPECTIONS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(test)]
pub(super) fn inspections() -> (usize, usize) {
    INSPECTIONS.with(std::cell::Cell::get)
}
