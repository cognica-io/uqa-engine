//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Sequence identities and declarations shared by the AGE catalog projections.

use std::borrow::Cow;
use uqa_core::RelationIdentity;
use uqa_graph::GraphLabelInfo;
use uqa_sql::ast::SequenceDataType;
use uqa_sql::catalog::resolution::CatalogRelationKind;
use uqa_sql::schema::sequences::definition::SequenceDefinition;
use uqa_sql::{ResultRow, SQLError};

use super::super::pg_catalog::pg_class_catalog_row;
use super::{
    graph_catalog_entries, label_sequence_name, recorded_label_oids, relation_oid, CatalogReadView,
    LABEL_ID_SEQUENCE,
};

pub(in crate::catalog::projection) struct AGESequence<'a> {
    pub(in crate::catalog::projection) graph: &'a str,
    label: Option<&'a GraphLabelInfo>,
}

impl<'a> AGESequence<'a> {
    pub(super) fn new(graph: &'a str, label: Option<&'a GraphLabelInfo>) -> Self {
        Self { graph, label }
    }

    pub(in crate::catalog::projection) fn name(&self) -> Cow<'static, str> {
        self.label
            .map_or(Cow::Borrowed(LABEL_ID_SEQUENCE), |label| {
                Cow::Owned(label_sequence_name(&label.name))
            })
    }

    pub(in crate::catalog::projection) fn oid(&self, catalog: &CatalogReadView) -> i64 {
        let recorded = match self.label {
            Some(label) => {
                recorded_label_oids(catalog, self.graph, label).map(|oids| oids.sequence)
            }
            None => catalog
                .graph_catalog_oids(self.graph)
                .map(|oids| oids.label_sequence),
        };
        recorded.map_or_else(
            || {
                relation_oid(
                    CatalogRelationKind::Sequence.catalog_code(),
                    self.graph,
                    &self.name(),
                )
            },
            i64::from,
        )
    }

    pub(super) fn class_row(&self, catalog: &CatalogReadView) -> ResultRow {
        pg_class_catalog_row(
            catalog,
            self.oid(catalog),
            0,
            self.graph,
            &self.name(),
            CatalogRelationKind::Sequence.catalog_code(),
            0,
            0.0,
            false,
            false,
        )
    }

    pub(in crate::catalog::projection) fn definition(&self) -> SequenceDefinition {
        let (ty, maximum, cycle) = if self.label.is_some() {
            (
                SequenceDataType::BigInt,
                i64::try_from(uqa_graph::MAX_GRAPHID_SEQUENCE).expect("48-bit sequence"),
                false,
            )
        } else {
            (
                SequenceDataType::Integer,
                i64::from(uqa_graph::MAX_GRAPHID_LABEL_ID),
                true,
            )
        };
        SequenceDefinition {
            max_value: maximum,
            cycle,
            ..SequenceDefinition::initial(1, 1, ty)
        }
    }

    pub(super) fn position_row(&self, catalog: &CatalogReadView) -> Result<ResultRow, SQLError> {
        let declaration = self.definition();
        let position = uqa_storage::catalog::SequenceValuePosition::unit_stride(
            declaration.start,
            declaration.max_value,
            self.last_value(catalog)?,
        );
        Ok(crate::catalog::sequence::position_row(position))
    }

    pub(in crate::catalog::projection) fn last_value(
        &self,
        catalog: &CatalogReadView,
    ) -> Result<Option<i64>, SQLError> {
        if let Some(label) = self.label {
            let last = i64::try_from(label.last_sequence).unwrap_or(i64::MAX);
            return Ok((last > 0).then_some(last));
        }
        // Graph creation allocates an ID for each of the two default labels.
        let next = catalog
            .graph_next_label_id(self.graph)?
            .unwrap_or(u64::from(uqa_graph::FIRST_USER_LABEL_ID));
        Ok(Some(i64::from(uqa_graph::label_sequence_value(
            next.saturating_sub(1),
        ))))
    }
}

pub(in crate::catalog::projection) fn visit_age_sequences(
    catalog: &CatalogReadView,
    mut visit: impl FnMut(AGESequence<'_>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    for entry in graph_catalog_entries(catalog)? {
        visit(AGESequence::new(&entry.name, None))?;
        for label in &entry.labels {
            visit(AGESequence::new(&entry.name, Some(label)))?;
        }
    }
    Ok(())
}

pub(in crate::catalog::projection) fn visit_age_relation_identities(
    catalog: &CatalogReadView,
    mut visit: impl FnMut(RelationIdentity, i64, CatalogRelationKind),
) -> Result<(), SQLError> {
    visit_age_sequences(catalog, |sequence| {
        if let Some(label) = sequence.label {
            visit(
                RelationIdentity::new(sequence.graph, &label.name),
                super::label_relation_oid(catalog, sequence.graph, label),
                CatalogRelationKind::Table,
            );
        }
        visit(
            RelationIdentity::new(sequence.graph, sequence.name()),
            sequence.oid(catalog),
            CatalogRelationKind::Sequence,
        );
        Ok(())
    })
}
