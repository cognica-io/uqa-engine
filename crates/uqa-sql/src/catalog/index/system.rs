//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bootstrap B-tree indexes and their optional owning constraints on projected system catalogs.

use crate::catalog::VirtualRelation;

pub struct SystemKey {
    pub relation: VirtualRelation,
    pub name: &'static str,
    pub(crate) bootstrap_heap_offsets: (u16, u16),
    pub index_oid: i64,
    pub constraint: Option<SystemKeyConstraint>,
    pub columns: &'static [SystemKeyColumn],
}

#[derive(Clone, Copy)]
pub enum SystemKeyConstraint {
    Primary(i64),
    Unique(i64),
}

impl SystemKeyConstraint {
    pub const fn oid(self) -> i64 {
        match self {
            Self::Primary(oid) | Self::Unique(oid) => oid,
        }
    }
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
            constraint: Some(SystemKeyConstraint::Primary(10_212)),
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
            constraint: Some(SystemKeyConstraint::Unique(10_213)),
            columns: &[SystemKeyColumn::new("spcname")],
        },
        Self {
            relation: VirtualRelation::PgShDescription,
            name: "pg_shdescription_o_c_index",
            bootstrap_heap_offsets: (93, 2017),
            index_oid: 2397,
            constraint: Some(SystemKeyConstraint::Primary(10_223)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_271)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_275)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_210)),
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
            constraint: Some(SystemKeyConstraint::Unique(10_276)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_278)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_291)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_250)),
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
            constraint: Some(SystemKeyConstraint::Unique(10_251)),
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
            constraint: Some(SystemKeyConstraint::Unique(10_224)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_226)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_230)),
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
            constraint: Some(SystemKeyConstraint::Unique(10_231)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_233)),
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
            constraint: Some(SystemKeyConstraint::Unique(10_234)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_236)),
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
            constraint: Some(SystemKeyConstraint::Unique(10_237)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_239)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_162)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_165)),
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
            constraint: Some(SystemKeyConstraint::Unique(10_279)),
            columns: &[SystemKeyColumn::new("parname")],
        },
        Self {
            relation: VirtualRelation::PgParameterACL,
            name: "pg_parameter_acl_oid_index",
            bootstrap_heap_offsets: (121, 2465),
            index_oid: 6247,
            constraint: Some(SystemKeyConstraint::Primary(10_281)),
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
            constraint: Some(SystemKeyConstraint::Primary(10_255)),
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
            constraint: Some(SystemKeyConstraint::Unique(10_256)),
            columns: &[
                SystemKeyColumn::new("polrelid"),
                SystemKeyColumn::new("polname"),
            ],
        },
        Self {
            relation: VirtualRelation::PgStatisticExt,
            name: "pg_statistic_ext_oid_index",
            bootstrap_heap_offsets: (144, 2801),
            index_oid: 3380,
            constraint: Some(SystemKeyConstraint::Primary(10_173)),
            columns: &[SystemKeyColumn::required(
                "oid",
                10_172,
                "pg_statistic_ext_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgStatisticExt,
            name: "pg_statistic_ext_name_index",
            bootstrap_heap_offsets: (145, 2802),
            index_oid: 3997,
            constraint: Some(SystemKeyConstraint::Unique(10_174)),
            columns: &[
                SystemKeyColumn::new("stxname"),
                SystemKeyColumn::new("stxnamespace"),
            ],
        },
        Self {
            relation: VirtualRelation::PgStatisticExt,
            name: "pg_statistic_ext_relid_index",
            bootstrap_heap_offsets: (146, 2804),
            index_oid: 3379,
            constraint: None,
            columns: &[SystemKeyColumn::new("stxrelid")],
        },
        Self {
            relation: VirtualRelation::PgStatisticExtData,
            name: "pg_statistic_ext_data_stxoid_inh_index",
            bootstrap_heap_offsets: (150, 2843),
            index_oid: 3433,
            constraint: Some(SystemKeyConstraint::Primary(10_177)),
            columns: &[
                SystemKeyColumn::required(
                    "stxoid",
                    10_175,
                    "pg_statistic_ext_data_stxoid_not_null",
                ),
                SystemKeyColumn::required(
                    "stxdinherit",
                    10_176,
                    "pg_statistic_ext_data_stxdinherit_not_null",
                ),
            ],
        },
        Self {
            relation: VirtualRelation::PgPublication,
            name: "pg_publication_oid_index",
            bootstrap_heap_offsets: (181, 3193),
            index_oid: 6110,
            constraint: Some(SystemKeyConstraint::Primary(10293)),
            columns: &[SystemKeyColumn::required(
                "oid",
                10292,
                "pg_publication_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgPublication,
            name: "pg_publication_pubname_index",
            bootstrap_heap_offsets: (182, 3194),
            index_oid: 6111,
            constraint: Some(SystemKeyConstraint::Unique(10294)),
            columns: &[SystemKeyColumn::new("pubname")],
        },
        Self {
            relation: VirtualRelation::PgPublicationNamespace,
            name: "pg_publication_namespace_oid_index",
            bootstrap_heap_offsets: (184, 3198),
            index_oid: 6238,
            constraint: Some(SystemKeyConstraint::Primary(10296)),
            columns: &[SystemKeyColumn::required(
                "oid",
                10295,
                "pg_publication_namespace_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgPublicationNamespace,
            name: "pg_publication_namespace_pnnspid_pnpubid_index",
            bootstrap_heap_offsets: (185, 3199),
            index_oid: 6239,
            constraint: Some(SystemKeyConstraint::Unique(10297)),
            columns: &[
                SystemKeyColumn::new("pnnspid"),
                SystemKeyColumn::new("pnpubid"),
            ],
        },
        Self {
            relation: VirtualRelation::PgPublicationRel,
            name: "pg_publication_rel_oid_index",
            bootstrap_heap_offsets: (187, 3206),
            index_oid: 6112,
            constraint: Some(SystemKeyConstraint::Primary(10299)),
            columns: &[SystemKeyColumn::required(
                "oid",
                10298,
                "pg_publication_rel_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgPublicationRel,
            name: "pg_publication_rel_prrelid_prpubid_index",
            bootstrap_heap_offsets: (188, 3207),
            index_oid: 6113,
            constraint: Some(SystemKeyConstraint::Unique(10300)),
            columns: &[
                SystemKeyColumn::new("prrelid"),
                SystemKeyColumn::new("prpubid"),
            ],
        },
        Self {
            relation: VirtualRelation::PgPublicationRel,
            name: "pg_publication_rel_prpubid_index",
            bootstrap_heap_offsets: (189, 3209),
            index_oid: 6116,
            constraint: None,
            columns: &[SystemKeyColumn::new("prpubid")],
        },
        Self {
            relation: VirtualRelation::PgReplicationOrigin,
            name: "pg_replication_origin_roiident_index",
            bootstrap_heap_offsets: (192, 3217),
            index_oid: 6001,
            constraint: Some(SystemKeyConstraint::Primary(10258)),
            columns: &[SystemKeyColumn::required(
                "roident",
                10257,
                "pg_replication_origin_roident_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgReplicationOrigin,
            name: super::super::replication_origins::ORIGIN_NAME_INDEX,
            bootstrap_heap_offsets: (193, 3218),
            index_oid: 6002,
            constraint: Some(SystemKeyConstraint::Unique(10259)),
            columns: &[SystemKeyColumn::new("roname")],
        },
        Self {
            relation: VirtualRelation::PgSubscription,
            name: "pg_subscription_oid_index",
            bootstrap_heap_offsets: (195, 3223),
            index_oid: 6114,
            constraint: Some(SystemKeyConstraint::Primary(10302)),
            columns: &[SystemKeyColumn::required(
                "oid",
                10301,
                "pg_subscription_oid_not_null",
            )],
        },
        Self {
            relation: VirtualRelation::PgSubscription,
            name: super::super::subscriptions::SUBSCRIPTION_NAME_INDEX,
            bootstrap_heap_offsets: (196, 3224),
            index_oid: 6115,
            constraint: Some(SystemKeyConstraint::Unique(10303)),
            columns: &[
                SystemKeyColumn::new("subdbid"),
                SystemKeyColumn::new("subname"),
            ],
        },
        Self {
            relation: VirtualRelation::PgSubscriptionRel,
            name: "pg_subscription_rel_srrelid_srsubid_index",
            bootstrap_heap_offsets: (198, 3230),
            index_oid: 6117,
            constraint: Some(SystemKeyConstraint::Primary(10306)),
            columns: &[
                SystemKeyColumn::required("srrelid", 10304, "pg_subscription_rel_srrelid_not_null"),
                SystemKeyColumn::required("srsubid", 10305, "pg_subscription_rel_srsubid_not_null"),
            ],
        },
    ];

    pub fn named(schema: &str, name: &str) -> Option<&'static Self> {
        Self::ALL
            .iter()
            .find(|key| key.relation.namespace() == schema && key.name == name)
    }
}
