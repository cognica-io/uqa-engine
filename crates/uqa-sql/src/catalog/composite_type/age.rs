//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable AGE relation types participate in ordinary composite lookup
//! without becoming mutable user declarations or backup payloads.

use super::{StoredComposite, StoredCompositeAttribute};
use crate::catalog::{self, AGEBaseType, AG_CATALOG_SCHEMA};
use std::sync::LazyLock;
use uqa_core::{
    agtype::{CypherResultType, EntityKind},
    catalog_role::RoleIdentity,
    RelationIdentity,
};

fn declarations() -> &'static [(CypherResultType, StoredComposite)] {
    static TYPES: LazyLock<[(CypherResultType, StoredComposite); 2]> = LazyLock::new(|| {
        [
            (CypherResultType::Vertex, EntityKind::Vertex),
            (CypherResultType::Edge, EntityKind::Edge),
        ]
        .map(|(result, kind)| {
            let name = kind.name();
            let oid = catalog::ag_catalog_type_oid(name);
            let relation_oid = u32::try_from(catalog::oids::relation_oid(
                "relation",
                AG_CATALOG_SCHEMA,
                name,
            ))
            .expect("AGE relation identity");
            let attributes = kind
                .fields()
                .iter()
                .enumerate()
                .map(|(index, field)| {
                    let ty = if field.graph_id() {
                        AGEBaseType::GraphID
                    } else {
                        AGEBaseType::Value
                    };
                    StoredCompositeAttribute {
                        name: field.name().into(),
                        ty: ty.column_type(),
                        collation: None,
                        collation_oid: None,
                        number: i16::try_from(index + 1).expect("AGE record width"),
                        dropped: false,
                    }
                })
                .collect();
            (
                result,
                StoredComposite {
                    object_id: u128::from(oid).to_be_bytes(),
                    oid,
                    relation_oid,
                    array_oid: catalog::age_array_type_oid(name),
                    array_name: catalog::array_type_names::array_type_name(name, 0),
                    identity: RelationIdentity::new(AG_CATALOG_SCHEMA, name),
                    owner: RoleIdentity::BOOTSTRAP,
                    attributes,
                    usage_acl: None,
                },
            )
        })
    });
    TYPES.as_slice()
}

pub fn age_composites<'a>() -> impl Iterator<Item = &'a StoredComposite> {
    let declarations: &'a [_] = declarations();
    declarations.iter().map(|(_, definition)| definition)
}

pub fn age_composite(ty: CypherResultType) -> Option<&'static StoredComposite> {
    declarations()
        .iter()
        .find_map(|(kind, definition)| (*kind == ty).then_some(definition))
}
