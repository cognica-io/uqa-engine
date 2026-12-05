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
            relation: VirtualRelation::PgDatabaseRoleSetting,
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
        Self {
            relation: VirtualRelation::PgTsConfig,
            name: "pg_ts_config_cfgname_index",
            bootstrap_heap_offsets: (107, 2241),
            index_oid: 3608,
            constraint_oid: 10_224,
            primary: false,
            columns: &[
                SystemKeyColumn::new("cfgname"),
                SystemKeyColumn::new("cfgnamespace"),
            ],
        },
        Self {
            relation: VirtualRelation::PgTsConfig,
            name: "pg_ts_config_oid_index",
            bootstrap_heap_offsets: (108, 2257),
            index_oid: 3712,
            constraint_oid: 10_226,
            primary: true,
            columns: &[SystemKeyColumn::required(
                "oid",
                10_225,
                "pg_ts_config_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgTsConfigMap,
            name: "pg_ts_config_map_index",
            bootstrap_heap_offsets: (109, 2273),
            index_oid: 3609,
            constraint_oid: 10_230,
            primary: true,
            columns: &[
                SystemKeyColumn::required("mapcfg", 10_227, "pg_ts_config_map_mapcfg_not_null"),
                SystemKeyColumn::required(
                    "maptokentype",
                    10_228,
                    "pg_ts_config_map_maptokentype_not_null",
                ),
                SystemKeyColumn::required("mapseqno", 10_229, "pg_ts_config_map_mapseqno_not_null"),
            ],
        },
        Self {
            relation: VirtualRelation::PgTsDict,
            name: "pg_ts_dict_dictname_index",
            bootstrap_heap_offsets: (110, 2289),
            index_oid: 3604,
            constraint_oid: 10_231,
            primary: false,
            columns: &[
                SystemKeyColumn::new("dictname"),
                SystemKeyColumn::new("dictnamespace"),
            ],
        },
        Self {
            relation: VirtualRelation::PgTsDict,
            name: "pg_ts_dict_oid_index",
            bootstrap_heap_offsets: (111, 2305),
            index_oid: 3605,
            constraint_oid: 10_233,
            primary: true,
            columns: &[SystemKeyColumn::required(
                "oid",
                10_232,
                "pg_ts_dict_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgTsParser,
            name: "pg_ts_parser_prsname_index",
            bootstrap_heap_offsets: (112, 2321),
            index_oid: 3606,
            constraint_oid: 10_234,
            primary: false,
            columns: &[
                SystemKeyColumn::new("prsname"),
                SystemKeyColumn::new("prsnamespace"),
            ],
        },
        Self {
            relation: VirtualRelation::PgTsParser,
            name: "pg_ts_parser_oid_index",
            bootstrap_heap_offsets: (113, 2337),
            index_oid: 3607,
            constraint_oid: 10_236,
            primary: true,
            columns: &[SystemKeyColumn::required(
                "oid",
                10_235,
                "pg_ts_parser_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgTsTemplate,
            name: "pg_ts_template_tmplname_index",
            bootstrap_heap_offsets: (114, 2353),
            index_oid: 3766,
            constraint_oid: 10_237,
            primary: false,
            columns: &[
                SystemKeyColumn::new("tmplname"),
                SystemKeyColumn::new("tmplnamespace"),
            ],
        },
        Self {
            relation: VirtualRelation::PgTsTemplate,
            name: "pg_ts_template_oid_index",
            bootstrap_heap_offsets: (115, 2369),
            index_oid: 3767,
            constraint_oid: 10_239,
            primary: true,
            columns: &[SystemKeyColumn::required(
                "oid",
                10_238,
                "pg_ts_template_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgLargeObjectMetadata,
            name: "pg_largeobject_metadata_oid_index",
            bootstrap_heap_offsets: (117, 2401),
            index_oid: 2996,
            constraint_oid: 10_162,
            primary: true,
            columns: &[SystemKeyColumn::required(
                "oid",
                10_161,
                "pg_largeobject_metadata_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgLargeObject,
            name: "pg_largeobject_loid_pn_index",
            bootstrap_heap_offsets: (118, 2417),
            index_oid: 2683,
            constraint_oid: 10_165,
            primary: true,
            columns: &[
                SystemKeyColumn::required("loid", 10_163, "pg_largeobject_loid_not_null"),
                SystemKeyColumn::required("pageno", 10_164, "pg_largeobject_pageno_not_null"),
            ],
        },
        Self {
            relation: VirtualRelation::PgParameterACL,
            name: "pg_parameter_acl_parname_index",
            bootstrap_heap_offsets: (120, 2449),
            index_oid: 6246,
            constraint_oid: 10_279,
            primary: false,
            columns: &[SystemKeyColumn::new("parname")],
        },
        Self {
            relation: VirtualRelation::PgParameterACL,
            name: "pg_parameter_acl_oid_index",
            bootstrap_heap_offsets: (121, 2465),
            index_oid: 6247,
            constraint_oid: 10_281,
            primary: true,
            columns: &[SystemKeyColumn::required(
                "oid",
                10_280,
                "pg_parameter_acl_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgPolicy,
            name: "pg_policy_oid_index",
            bootstrap_heap_offsets: (124, 2513),
            index_oid: 3257,
            constraint_oid: 10_255,
            primary: true,
            columns: &[SystemKeyColumn::required(
                "oid",
                10_254,
                "pg_policy_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgPolicy,
            name: "pg_policy_polrelid_polname_index",
            bootstrap_heap_offsets: (125, 2529),
            index_oid: 3258,
            constraint_oid: 10_256,
            primary: false,
            columns: &[
                SystemKeyColumn::new("polrelid"),
                SystemKeyColumn::new("polname"),
            ],
        },
    ];

    pub fn named(schema: &str, name: &str) -> Option<&'static Self> {
        Self::ALL
            .iter()
            .find(|key| key.relation.namespace() == schema && key.name == name)
    }
}
