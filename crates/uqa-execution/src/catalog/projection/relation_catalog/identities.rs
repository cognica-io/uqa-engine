//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation identities for name and kind lookup, without row counts or expression projection.

use crate::catalog::{CatalogReadView, RelationNameResolution};
use uqa_core::RelationIdentity;
use uqa_sql::catalog::resolution::{CatalogRelationKind, RelationKind};
use uqa_sql::SQLError;

pub(in crate::catalog::projection) struct RelationCatalogIdentity {
    pub oid: i64,
    pub relation: RelationIdentity,
    pub kind: CatalogRelationKind,
}

impl RelationCatalogIdentity {
    fn new(oid: i64, relation: &RelationIdentity, kind: CatalogRelationKind) -> Self {
        Self {
            oid,
            relation: relation.clone(),
            kind,
        }
    }
}

pub(in crate::catalog::projection) fn relation_catalog_identities(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<Vec<RelationCatalogIdentity>, SQLError> {
    use super::super::{ag_catalog, pg_catalog::catalog_index_relations};
    let snapshot = catalog.snapshot();
    let definitions = &snapshot.definitions;
    let names = super::super::VirtualRelation::InformationSchemaCatalogName;
    let mut out = vec![RelationCatalogIdentity::new(
        names.oid(),
        &RelationIdentity::new(names.namespace(), names.name()),
        names.relation_kind().catalog_kind(false),
    )];
    out.extend(snapshot.tables.iter().map(|(name, table)| {
        RelationCatalogIdentity::new(
            i64::from(table.catalog_oids.relation),
            name,
            RelationKind::Table.catalog_kind(table.hierarchy.partition_spec.is_some()),
        )
    }));
    out.extend(definitions.views.iter().map(|(name, view)| {
        RelationCatalogIdentity::new(
            super::super::view_relation_oid(view),
            name,
            RelationKind::from(view.kind).catalog_kind(false),
        )
    }));
    out.extend(definitions.foreign_tables.iter().map(|(name, table)| {
        RelationCatalogIdentity::new(
            super::super::foreign_table_relation_oid(table),
            name,
            CatalogRelationKind::ForeignTable,
        )
    }));
    out.extend(definitions.sequences.keys().map(|name| {
        let object_id = definitions
            .sequences
            .object_id(name)
            .copied()
            .unwrap_or_default();
        RelationCatalogIdentity::new(
            catalog.sequence_catalog_oid(&object_id),
            name,
            CatalogRelationKind::Sequence,
        )
    }));
    out.extend(
        catalog_index_relations(catalog, resolution)?
            .iter()
            .chain(super::super::pg_catalog::system_indexes::indexes())
            .map(|index| RelationCatalogIdentity::new(index.oid(), &index.relation, index.relkind)),
    );
    out.extend(catalog.composites().map(|definition| {
        RelationCatalogIdentity::new(
            i64::from(definition.relation_oid),
            &definition.identity,
            CatalogRelationKind::CompositeType,
        )
    }));
    ag_catalog::visit_age_relation_identities(catalog, |relation, oid, kind| {
        out.push(RelationCatalogIdentity {
            oid,
            relation,
            kind,
        });
    })?;
    Ok(out)
}
