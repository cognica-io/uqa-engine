//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation-class address claims from unfiltered definitions, without table statistics or row scans.

use crate::catalog::{CatalogReadView, RelationNameResolution};
use uqa_core::RelationIdentity;
use uqa_sql::SQLError;

pub(crate) struct RelationClaim {
    pub relation: RelationIdentity,
    pub object_id: Option<[u8; 16]>,
    pub oid: i64,
}

pub(crate) fn relation_claims(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<Vec<RelationClaim>, SQLError> {
    collect_relation_claims(catalog, resolution, false)
}

pub(crate) fn legacy_relation_claims(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<Vec<RelationClaim>, SQLError> {
    collect_relation_claims(catalog, resolution, true)
}

fn collect_relation_claims(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    legacy: bool,
) -> Result<Vec<RelationClaim>, SQLError> {
    let snapshot = catalog.snapshot();
    let definitions = &snapshot.definitions;
    let mut claims = uqa_sql::catalog::SystemRelation::all()
        .map(|relation| RelationClaim {
            relation: RelationIdentity::new(relation.namespace(), relation.name()),
            object_id: Some(relation.object_id()),
            oid: relation.oid(),
        })
        .collect::<Vec<_>>();
    claims.extend(
        uqa_sql::catalog::index::system::SystemPrimaryKey::ALL
            .iter()
            .map(|key| RelationClaim {
                relation: RelationIdentity::new(key.relation.namespace(), key.name),
                object_id: None,
                oid: key.index_oid,
            }),
    );
    let mut append = |relation: &RelationIdentity, object_id: [u8; 16], oid: i64| {
        claims.push(RelationClaim {
            relation: relation.clone(),
            object_id: Some(object_id),
            oid,
        });
    };
    for (relation, table) in &snapshot.tables {
        append(
            relation,
            table.object_id,
            i64::from(table.catalog_oids.relation),
        );
    }
    for (relation, view) in definitions.views.iter() {
        append(
            relation,
            view.object_id,
            super::super::view_relation_oid(view),
        );
    }
    for (relation, table) in definitions.foreign_tables.iter() {
        append(
            relation,
            table.object_id,
            super::super::foreign_table_relation_oid(table),
        );
    }
    for (relation, object_id) in definitions.sequences.object_ids() {
        append(
            relation,
            *object_id,
            crate::catalog::sequence::catalog_oids::sequence_catalog_oid(
                definitions.sequences.catalog_oids(),
                object_id,
            ),
        );
    }
    let indexes = if legacy {
        std::borrow::Cow::Owned(super::super::pg_catalog::legacy_index_relations(
            catalog, resolution,
        )?)
    } else {
        std::borrow::Cow::Borrowed(super::super::pg_catalog::catalog_index_relations(
            catalog, resolution,
        )?)
    };
    for index in indexes.iter() {
        let oid = index.oid();
        claims.push(RelationClaim {
            relation: index.relation.clone(),
            object_id: index
                .definition
                .catalog
                .as_ref()
                .map(|identity| identity.identity.object_id),
            oid,
        });
    }
    super::super::ag_catalog::visit_age_relation_identities(catalog, |relation, oid, _| {
        claims.push(RelationClaim {
            relation,
            object_id: None,
            oid,
        });
    })?;
    Ok(claims)
}
