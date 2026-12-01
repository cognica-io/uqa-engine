//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bootstrap B-tree primary keys on projected system catalogs.

use crate::catalog::VirtualRelation;

pub struct SystemPrimaryKey {
    pub relation: VirtualRelation,
    pub name: &'static str,
    pub index_oid: i64,
    pub constraint_oid: i64,
    pub columns: &'static [SystemKeyColumn],
}

pub struct SystemKeyColumn {
    pub name: &'static str,
    pub not_null_constraint: Option<(i64, &'static str)>,
}

impl SystemPrimaryKey {
    pub const ALL: &'static [Self] = &[Self {
        relation: VirtualRelation::PgSequence,
        name: "pg_sequence_seqrelid_index",
        index_oid: 5002,
        constraint_oid: 10_291,
        columns: &[SystemKeyColumn {
            name: "seqrelid",
            not_null_constraint: Some((10_290, "pg_sequence_seqrelid_not_null")),
        }],
    }];

    pub fn named(schema: &str, name: &str) -> Option<&'static Self> {
        Self::ALL
            .iter()
            .find(|key| key.relation.namespace() == schema && key.name == name)
    }
}
