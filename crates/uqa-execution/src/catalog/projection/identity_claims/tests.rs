//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::projection::pg_catalog::TYPE_PROJECTION_BUILDS;
use crate::catalog::{test_support::empty_catalog, RelationLookupMode};
use std::sync::Arc;
use uqa_sql::catalog::security::BoundSchemaSecurity;

mod types;

#[test]
fn oid_initialization_excludes_bootstrap_namespaces_but_observes_user_claims() {
    let resolution = RelationNameResolution {
        search_path: vec!["public".into()],
        temporary_schema: "pg_temp_1".into(),
        temporary_namespace_allocated: false,
        current_user: "uqa".into(),
        lookup_mode: RelationLookupMode::Bound,
    };
    let mut snapshot = empty_catalog().snapshot().clone();
    snapshot.definitions.schemas =
        uqa_core::memory::RetainedValue::new(BoundSchemaSecurity::initial_catalog());
    assert_eq!(
        largest_catalog_oid(&CatalogReadView::new(snapshot.clone()), &resolution).unwrap(),
        None
    );
    uqa_core::memory::RetainedValue::make_mut(&mut snapshot.definitions.schemas)
        .insert(
            "retained".into(),
            BoundSchemaSecurity::bootstrap_with_oid("retained", 70_000),
        )
        .unwrap();
    assert_eq!(
        largest_catalog_oid(&CatalogReadView::new(snapshot), &resolution).unwrap(),
        Some(70_000)
    );
}

#[test]
fn local_origin_ids_do_not_advance_the_database_oid_counter() {
    use uqa_sql::catalog::{
        oids::FIRST_NORMAL_OBJECT_ID, replication_origins::ReplicationOriginID,
    };
    let mut snapshot = empty_catalog().snapshot().clone();
    let id = ReplicationOriginID::from_oid(FIRST_NORMAL_OBJECT_ID).unwrap();
    uqa_core::memory::RetainedValue::make_mut(&mut snapshot.definitions.replication_origins)
        .insert("remote".into(), id)
        .unwrap();
    let catalog = CatalogReadView::new(snapshot);
    assert_eq!(largest_catalog_oid(&catalog, &resolution()).unwrap(), None);
}

fn resolution() -> RelationNameResolution {
    RelationNameResolution {
        search_path: vec!["public".into()],
        temporary_schema: "pg_temp_1".into(),
        temporary_namespace_allocated: false,
        current_user: "uqa".into(),
        lookup_mode: crate::catalog::RelationLookupMode::Bound,
    }
}

#[test]
fn type_occupancy_reads_identities_without_building_type_rows() {
    let catalog = empty_catalog();
    let resolution = resolution();
    let before = TYPE_PROJECTION_BUILDS.get();
    for _ in 0..4 {
        assert!(catalog_oid_in_use(&catalog, &resolution, CatalogOidClass::Type, 23).unwrap());
        assert!(!catalog_oid_in_use(&catalog, &resolution, CatalogOidClass::Type, 99_999).unwrap());
    }
    assert_eq!(TYPE_PROJECTION_BUILDS.get() - before, 0);
}

#[test]
fn type_support_rows_occupy_their_oids_after_reopen() {
    use std::num::NonZeroU32;
    use uqa_core::memory::RetainedValue;
    use uqa_sql::{
        ast::CastContext,
        catalog::{
            casts::{CastConversion, CastKey, StoredCast},
            operators::OperandType,
            transforms::{Transform, TransformKey, TransformRoutines},
        },
    };

    let mut image = empty_catalog().snapshot().clone();
    let text = OperandType::Text as u32;
    let cast_oid = NonZeroU32::new(81_012).unwrap();
    RetainedValue::make_mut(&mut image.definitions.casts)
        .insert(
            CastKey::new(text, OperandType::Int4 as u32).unwrap(),
            StoredCast {
                oid: cast_oid,
                conversion: CastConversion::InputOutput,
                context: CastContext::Explicit,
                temporary: false,
            },
        )
        .unwrap();
    let view = CatalogReadView::new(image.clone());
    let names = resolution();
    assert!(catalog_oid_in_use(
        &view,
        &names,
        CatalogOidClass::Cast,
        i64::from(cast_oid.get())
    )
    .unwrap());
    assert_eq!(
        largest_catalog_oid(&view, &names).unwrap(),
        Some(cast_oid.get())
    );
    let transform_oid = NonZeroU32::new(cast_oid.get() + 1).unwrap();
    RetainedValue::make_mut(&mut image.definitions.transforms)
        .insert(
            TransformKey::new(text, 14).unwrap(),
            Transform {
                oid: transform_oid,
                routines: TransformRoutines::from_oids(81_011, 0).unwrap(),
                temporary: false,
            },
        )
        .unwrap();
    assert_eq!(
        largest_catalog_oid(&CatalogReadView::new(image), &names).unwrap(),
        Some(transform_oid.get())
    );
}
