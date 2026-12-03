//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bootstrap unique B-tree indexes on projected system catalogs.

use crate::catalog::VirtualRelation;

pub struct SystemKey {
    pub relation: VirtualRelation,
    pub name: &'static str,
    pub(crate) bootstrap_heap_offsets: (u16, u16),
    pub index_oid: i64,
    pub constraint_oid: i64,
    pub primary: bool,
    pub columns: &'static [SystemKeyColumn],
}

pub struct SystemKeyColumn {
    pub name: &'static str,
    pub not_null_constraint: Option<(i64, &'static str)>,
}

impl SystemKeyColumn {
    const fn required(name: &'static str, oid: i64, constraint: &'static str) -> Self {
        Self {
            name,
            not_null_constraint: Some((oid, constraint)),
        }
    }

    const fn new(name: &'static str) -> Self {
        Self {
            name,
            not_null_constraint: None,
        }
    }
}

impl SystemKey {
    pub const ALL: &'static [Self] = &[
        Self {
            relation: VirtualRelation::PgTablespace,
            name: "pg_tablespace_oid_index",
            bootstrap_heap_offsets: (91, 1985),
            index_oid: 2697,
            constraint_oid: 10_212,
            primary: true,
            columns: &[SystemKeyColumn::required(
                "oid",
                10_211,
                "pg_tablespace_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgTablespace,
            name: "pg_tablespace_spcname_index",
            bootstrap_heap_offsets: (92, 2001),
            index_oid: 2698,
            constraint_oid: 10_213,
            primary: false,
            columns: &[SystemKeyColumn::new("spcname")],
        },
        Self {
            relation: VirtualRelation::PgShDescription,
            name: "pg_shdescription_o_c_index",
            bootstrap_heap_offsets: (93, 2017),
            index_oid: 2397,
            constraint_oid: 10_223,
            primary: true,
            columns: &[
                SystemKeyColumn::required("objoid", 10_221, "pg_shdescription_objoid_not_null"),
                SystemKeyColumn::required("classoid", 10_222, "pg_shdescription_classoid_not_null"),
            ],
        },
        Self {
            relation: VirtualRelation::PgSecLabel,
            name: "pg_seclabel_object_index",
            bootstrap_heap_offsets: (94, 2033),
            index_oid: 3597,
            constraint_oid: 10_271,
            primary: true,
            columns: &[
                SystemKeyColumn::required("objoid", 10_267, "pg_seclabel_objoid_not_null"),
                SystemKeyColumn::required("classoid", 10_268, "pg_seclabel_classoid_not_null"),
                SystemKeyColumn::required("objsubid", 10_269, "pg_seclabel_objsubid_not_null"),
                SystemKeyColumn::required("provider", 10_270, "pg_seclabel_provider_not_null"),
            ],
        },
        Self {
            relation: VirtualRelation::PgShSecLabel,
            name: "pg_shseclabel_object_index",
            bootstrap_heap_offsets: (95, 2049),
            index_oid: 3593,
            constraint_oid: 10_275,
            primary: true,
            columns: &[
                SystemKeyColumn::required("objoid", 10_272, "pg_shseclabel_objoid_not_null"),
                SystemKeyColumn::required("classoid", 10_273, "pg_shseclabel_classoid_not_null"),
                SystemKeyColumn::required("provider", 10_274, "pg_shseclabel_provider_not_null"),
            ],
        },
        Self {
            relation: VirtualRelation::PgDbRoleSetting,
            name: "pg_db_role_setting_databaseid_rol_index",
            bootstrap_heap_offsets: (96, 2065),
            index_oid: 2965,
            constraint_oid: 10_210,
            primary: true,
            columns: &[
                SystemKeyColumn {
                    name: "setdatabase",
                    not_null_constraint: Some((10_208, "pg_db_role_setting_setdatabase_not_null")),
                },
                SystemKeyColumn {
                    name: "setrole",
                    not_null_constraint: Some((10_209, "pg_db_role_setting_setrole_not_null")),
                },
            ],
        },
        Self {
            relation: VirtualRelation::PgCollation,
            name: "pg_collation_name_enc_nsp_index",
            bootstrap_heap_offsets: (97, 2081),
            index_oid: 3164,
            constraint_oid: 10_276,
            primary: false,
            columns: &[
                SystemKeyColumn::new("collname"),
                SystemKeyColumn::new("collencoding"),
                SystemKeyColumn::new("collnamespace"),
            ],
        },
        Self {
            relation: VirtualRelation::PgCollation,
            name: "pg_collation_oid_index",
            bootstrap_heap_offsets: (98, 2097),
            index_oid: 3085,
            constraint_oid: 10_278,
            primary: true,
            columns: &[SystemKeyColumn {
                name: "oid",
                not_null_constraint: Some((10_277, "pg_collation_oid_not_null")),
            }],
        },
        Self {
            relation: VirtualRelation::PgSequence,
            name: "pg_sequence_seqrelid_index",
            bootstrap_heap_offsets: (99, 2113),
            index_oid: 5002,
            constraint_oid: 10_291,
            primary: true,
            columns: &[SystemKeyColumn {
                name: "seqrelid",
                not_null_constraint: Some((10_290, "pg_sequence_seqrelid_not_null")),
            }],
        },
        Self {
            relation: VirtualRelation::PgUserMapping,
            name: "pg_user_mapping_oid_index",
            bootstrap_heap_offsets: (100, 2129),
            index_oid: 174,
            constraint_oid: 10_250,
            primary: true,
            columns: &[SystemKeyColumn {
                name: "oid",
                not_null_constraint: Some((10_249, "pg_user_mapping_oid_not_null")),
            }],
        },
        Self {
            relation: VirtualRelation::PgUserMapping,
            name: "pg_user_mapping_user_server_index",
            bootstrap_heap_offsets: (101, 2145),
            index_oid: 175,
            constraint_oid: 10_251,
            primary: false,
            columns: &[
                SystemKeyColumn::new("umuser"),
                SystemKeyColumn::new("umserver"),
            ],
        },
    ];

    pub fn named(schema: &str, name: &str) -> Option<&'static Self> {
        Self::ALL
            .iter()
            .find(|key| key.relation.namespace() == schema && key.name == name)
    }
}
