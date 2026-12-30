//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared names and OIDs for implemented virtual catalog relations.

use super::{dependencies, resolution::RelationKind};

macro_rules! virtual_relations {
    ($($variant:ident => ($schema:literal, $name:literal, $kind:ident, $oid:expr, $row:literal, $attributes:literal $(; $row_type:expr, $array_type:expr, $required:expr)?)),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum VirtualRelation { $($variant),* }

        impl VirtualRelation {
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            pub(crate) const fn bootstrap_heap_offsets(self) -> (u16, u16) {
                match self { $(Self::$variant => ($row, $attributes)),* }
            }

            /// The declared relation, composite and array identities of a catalog with a row type.
            pub const fn row_descriptor(self) -> Option<&'static SystemCatalogDescriptor> {
                match self {
                    $($(Self::$variant => {
                        static DESCRIPTOR: SystemCatalogDescriptor = SystemCatalogDescriptor {
                            relation: VirtualRelation::$variant,
                            row_type: $row_type,
                            array_type: $array_type,
                            required_columns: u64::trailing_ones($required) as usize,
                        };
                        Some(&DESCRIPTOR)
                    },)?)*
                    _ => None,
                }
            }

            const fn required_attribute_mask(self) -> Option<u64> {
                match self {
                    $($(Self::$variant => Some($required),)?)*
                    _ => None,
                }
            }

            pub const fn namespace(self) -> &'static str {
                match self { $(Self::$variant => $schema),* }
            }

            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name),* }
            }

            pub const fn relation_kind(self) -> RelationKind {
                match self { $(Self::$variant => RelationKind::$kind),* }
            }

            pub fn oid(self) -> i64 {
                match self { $(Self::$variant => $oid),* }
            }

            /// Resolve decoded identifiers exactly; parser-owned case folding must not change quoted names.
            pub fn at(schema: &str, name: &str) -> Option<Self> {
                match (schema, name) { $(($schema, $name) => Some(Self::$variant),)* _ => None }
            }
        }
    };
}

// Catalog row types, array types and attribute nullability come from PostgreSQL 18.4. Bit zero describes attribute one. Relations with dedicated metadata projectors retain their own descriptors.
virtual_relations! {
    InformationSchemaCatalogName => ("information_schema", "information_schema_catalog_name", View, 13313, 1, 1),
    InformationSchemata => ("information_schema", "schemata", View, 13467, 2, 17),
    InformationTables => ("information_schema", "tables", View, 13510, 3, 33),
    InformationColumns => ("information_schema", "columns", View, 13381, 4, 57),
    InformationColumnPrivileges => ("information_schema", "column_privileges", View, 13371, 5, 113),
    InformationRoleColumnGrants => ("information_schema", "role_column_grants", View, 13429, 6, 129),
    InformationViews => ("information_schema", "views", View, 13568, 7, 145),
    InformationRoutines => ("information_schema", "routines", View, 13462, 8, 169),
    InformationSequences => ("information_schema", "sequences", View, 13471, 9, 265),
    InformationTableConstraints => ("information_schema", "table_constraints", View, 13496, 10, 289),
    InformationCheckConstraints => ("information_schema", "check_constraints", View, 13346, 11, 313),
    InformationDomainConstraints => ("information_schema", "domain_constraints", View, 13396, 12, 329),
    InformationConstraintColumnUsage => ("information_schema", "constraint_column_usage", View, 13386, 13, 345),
    InformationConstraintTableUsage => ("information_schema", "constraint_table_usage", View, 13391, 14, 361),
    InformationKeyColumnUsage => ("information_schema", "key_column_usage", View, 13414, 15, 377),
    PgNamespace => ("pg_catalog", "pg_namespace", Table, i64::from(dependencies::NAMESPACE_CLASS), 16, 401; 10_047, 10_046, 0x7),
    PgClass => ("pg_catalog", "pg_class", Table, i64::from(dependencies::RELATION_CLASS), 17, 417; 83, 273, 0x7FFF_FFFF),
    PgInherits => ("pg_catalog", "pg_inherits", Table, 2611, 18, 465; 10_005, 10_004, 0xF),
    PgPartitionedTable => ("pg_catalog", "pg_partitioned_table", Table, 3350, 19, 481; 10_099, 10_098, 0x7F),
    PgAttribute => ("pg_catalog", "pg_attribute", Table, 1249, 20, 497; 75, 270, 0x000F_FFFF),
    PgAttrdef => ("pg_catalog", "pg_attrdef", Table, i64::from(dependencies::ATTRIBUTE_DEFAULT_CLASS), 21, 537; 10_001, 10_000, 0xF),
    PgConstraint => ("pg_catalog", "pg_constraint", Table, i64::from(dependencies::CONSTRAINT_CLASS), 22, 553; 10_003, 10_002, 0x000F_FFFF),
    PgIndex => ("pg_catalog", "pg_index", Table, 2610, 23, 593; 10_007, 10_006, 0x0007_FFFF),
    PgTrigger => ("pg_catalog", "pg_trigger", Table, i64::from(dependencies::TRIGGER_CLASS), 24, 625; 10_037, 10_036, 0xFFFF),
    PgRewrite => ("pg_catalog", "pg_rewrite", Table, i64::from(dependencies::REWRITE_CLASS), 25, 657; 10_035, 10_034, 0xFF),
    PgRules => ("pg_catalog", "pg_rules", View, 12023, 26, 673; 12_025, 12_024, 0x0),
    PgTables => ("pg_catalog", "pg_tables", View, 12033, 27, 689; 12_035, 12_034, 0x0),
    PgViews => ("pg_catalog", "pg_views", View, 12028, 28, 705; 12_030, 12_029, 0x0),
    PgIndexes => ("pg_catalog", "pg_indexes", View, 12043, 29, 721; 12_045, 12_044, 0x0),
    PgType => ("pg_catalog", "pg_type", Table, i64::from(dependencies::TYPE_CLASS), 30, 737; 71, 210, 0x1FFF_FFFF),
    PgCast => ("pg_catalog", "pg_cast", Table, i64::from(dependencies::CAST_CLASS), 31, 777; 10_043, 10_042, 0x3F),
    PgConversion => ("pg_catalog", "pg_conversion", Table, 2607, 32, 793; 10_049, 10_048, 0xFF),
    PgTransform => ("pg_catalog", "pg_transform", Table, i64::from(dependencies::TRANSFORM_CLASS), 33, 809; 10_103, 10_102, 0x1F),
    PgOperator => ("pg_catalog", "pg_operator", Table, i64::from(dependencies::OPERATOR_CLASS), 34, 825; 10_009, 10_008, 0x7FFF),
    PgAmop => ("pg_catalog", "pg_amop", Table, 2602, 35, 849; 10_017, 10_016, 0x1FF),
    PgAmproc => ("pg_catalog", "pg_amproc", Table, 2603, 36, 873; 10_019, 10_018, 0x3F),
    PgOpclass => ("pg_catalog", "pg_opclass", Table, i64::from(dependencies::OPCLASS_CLASS), 37, 889; 10_013, 10_012, 0x1FF),
    PgOpfamily => ("pg_catalog", "pg_opfamily", Table, i64::from(dependencies::OPFAMILY_CLASS), 38, 913; 10_011, 10_010, 0x1F),
    PgAm => ("pg_catalog", "pg_am", Table, 2601, 39, 929; 10_015, 10_014, 0xF),
    PgRange => ("pg_catalog", "pg_range", Table, 3541, 40, 945; 10_101, 10_100, 0x7F),
    PgEnum => ("pg_catalog", "pg_enum", Table, i64::from(dependencies::ENUM_CLASS), 41, 961; 10_045, 10_044, 0xF),
    PgProc => ("pg_catalog", "pg_proc", Table, i64::from(dependencies::PROCEDURE_CLASS), 42, 977; 81, 272, 0x020F_FFFF),
    PgAggregate => ("pg_catalog", "pg_aggregate", Table, i64::from(dependencies::AGGREGATE_CLASS), 43, 1017; 10_027, 10_026, 0x000F_FFFF),
    PgLanguage => ("pg_catalog", "pg_language", Table, i64::from(dependencies::LANGUAGE_CLASS), 44, 1049),
    PgExtension => ("pg_catalog", "pg_extension", Table, i64::from(dependencies::EXTENSION_CLASS), 45, 1073),
    PgAvailableExtensions => ("pg_catalog", "pg_available_extensions", View, 12081, 46, 1089; 12_083, 12_082, 0x0),
    PgAvailableExtensionVersions => ("pg_catalog", "pg_available_extension_versions", View, 12085, 47, 1105; 12_087, 12_086, 0x0),
    PgForeignDataWrapper => ("pg_catalog", "pg_foreign_data_wrapper", Table, i64::from(dependencies::FOREIGN_WRAPPER_CLASS), 48, 1129; 10_076, 10_075, 0x1F),
    PgForeignServer => ("pg_catalog", "pg_foreign_server", Table, i64::from(dependencies::FOREIGN_SERVER_CLASS), 49, 1145; 10_078, 10_077, 0xF),
    PgUserMapping => ("pg_catalog", "pg_user_mapping", Table, i64::from(dependencies::USER_MAPPING_CLASS), 50, 1161; 10_080, 10_079, 0x7),
    PgUserMappings => ("pg_catalog", "pg_user_mappings", View, 12338, 51, 1177; 12_340, 12_339, 0x0),
    PgForeignTable => ("pg_catalog", "pg_foreign_table", Table, 3118, 52, 1193; 10_082, 10_081, 0x3),
    PgDatabaseRoleSetting => ("pg_catalog", "pg_db_role_setting", Table, 2964, 53, 1209; 10_054, 10_053, 0x3),
    PgDatabase => ("pg_catalog", "pg_database", Table, i64::from(dependencies::DATABASE_CLASS), 54, 1225; 1_248, 10_052, 0x3FFF),
    PgAuthid => ("pg_catalog", "pg_authid", Table, i64::from(dependencies::ROLE_CLASS), 55, 1257; 2_842, 10_057, 0x3FF),
    PgAuthMembers => ("pg_catalog", "pg_auth_members", Table, i64::from(dependencies::ROLE_MEMBERSHIP_CLASS), 56, 1281; 2_843, 10_058, 0x7F),
    PgDefaultACL => ("pg_catalog", "pg_default_acl", Table, i64::from(dependencies::DEFAULT_ACL_CLASS), 57, 1297; 10_088, 10_087, 0x1F),
    PgInitPrivs => ("pg_catalog", "pg_init_privs", Table, i64::from(dependencies::INIT_PRIVS_CLASS), 58, 1313; 10_090, 10_089, 0x1F),
    PgSecLabel => ("pg_catalog", "pg_seclabel", Table, 3596, 59, 1329; 10_092, 10_091, 0x1F),
    PgShSecLabel => ("pg_catalog", "pg_shseclabel", Table, 3592, 60, 1345; 4_066, 10_093, 0xF),
    PgSecLabels => ("pg_catalog", "pg_seclabels", View, 12099, 61, 1361; 12_101, 12_100, 0x0),
    PgRoles => ("pg_catalog", "pg_roles", View, 12000, 62, 1377; 12_002, 12_001, 0x0),
    PgUser => ("pg_catalog", "pg_user", View, 12014, 63, 1401; 12_016, 12_015, 0x0),
    PgShadow => ("pg_catalog", "pg_shadow", View, 12005, 64, 1425; 12_007, 12_006, 0x0),
    PgGroup => ("pg_catalog", "pg_group", View, 12010, 65, 1449; 12_012, 12_011, 0x0),
    PgStatistic => ("pg_catalog", "pg_statistic", Table, i64::from(dependencies::STATISTIC_CLASS), 66, 1465; 10_029, 10_028, 0x001F_FFFF),
    PgStats => ("pg_catalog", "pg_stats", View, 12053, 67, 1505; 12_055, 12_054, 0x0),
    PgSettings => ("pg_catalog", "pg_settings", View, 12104, 68, 1537; 12_106, 12_105, 0x0),
    PgTimezoneAbbrevs => ("pg_catalog", "pg_timezone_abbrevs", View, 12122, 69, 1569; 12_124, 12_123, 0x0),
    PgTimezoneNames => ("pg_catalog", "pg_timezone_names", View, 12126, 70, 1585; 12_128, 12_127, 0x0),
    PgPreparedTransactions => ("pg_catalog", "pg_prepared_xacts", View, 12090, 205, 3321; 12_092, 12_091, 0x0),
    PgPreparedStatements => ("pg_catalog", "pg_prepared_statements", View, 12095, 71, 1601; 12_097, 12_096, 0x0),
    PgLocks => ("pg_catalog", "pg_locks", View, 12073, 72, 1617; 12_075, 12_074, 0x0),
    PgWaitEvents => ("pg_catalog", "pg_wait_events", View, 12351, 73, 1641; 12_353, 12_352, 0x0),
    PgCursors => ("pg_catalog", "pg_cursors", View, 12077, 74, 1657; 12_079, 12_078, 0x0),
    PgDescription => ("pg_catalog", "pg_description", Table, 2609, 75, 1673; 10_041, 10_040, 0xF),
    PgShDescription => ("pg_catalog", "pg_shdescription", Table, 2396, 76, 1689; 10_062, 10_061, 0x7),
    PgTablespace => ("pg_catalog", "pg_tablespace", Table, i64::from(dependencies::TABLESPACE_CLASS), 77, 1705; 10_056, 10_055, 0x7),
    PgDepend => ("pg_catalog", "pg_depend", Table, 2608, 78, 1721; 10_051, 10_050, 0x7F),
    PgShdepend => ("pg_catalog", "pg_shdepend", Table, 1214, 79, 1737; 10_060, 10_059, 0x7F),
    PgMatviews => ("pg_catalog", "pg_matviews", View, 12038, 80, 1753; 12_040, 12_039, 0x0),
    PgCollation => ("pg_catalog", "pg_collation", Table, i64::from(dependencies::COLLATION_CLASS), 81, 1769; 10_095, 10_094, 0x7F),
    PgSequence => ("pg_catalog", "pg_sequence", Table, 2224, 82, 1793; 10_105, 10_104, 0xFF),
    PgSequences => ("pg_catalog", "pg_sequences", View, 12048, 83, 1809; 12_050, 12_049, 0x0),
    AGGraph => ("ag_catalog", "ag_graph", Table, super::oids::relation_oid("relation", VirtualRelation::AGGraph.namespace(), VirtualRelation::AGGraph.name()), 84, 1833; super::ag_catalog_type_oid(VirtualRelation::AGGraph.name()), super::age_array_type_oid(VirtualRelation::AGGraph.name()), 0b111),
    AGLabel => ("ag_catalog", "ag_label", Table, super::oids::relation_oid("relation", VirtualRelation::AGLabel.namespace(), VirtualRelation::AGLabel.name()), 85, 1857; super::ag_catalog_type_oid(VirtualRelation::AGLabel.name()), super::age_array_type_oid(VirtualRelation::AGLabel.name()), 0b11_0011),
    PgEventTrigger => ("pg_catalog", "pg_event_trigger", Table, i64::from(dependencies::EVENT_TRIGGER_CLASS), 86, 1881; 10_039, 10_038, 0x3F),
    PgLargeObjectMetadata => ("pg_catalog", "pg_largeobject_metadata", Table, 2995, 87, 1897; 10_023, 10_022, 0x3),
    PgTsConfig => ("pg_catalog", "pg_ts_config", Table, i64::from(dependencies::TEXT_SEARCH_CONFIG_CLASS), 102, 2161; 10_064, 10_063, 0x1F),
    PgTsConfigMap => ("pg_catalog", "pg_ts_config_map", Table, 3603, 103, 2177; 10_066, 10_065, 0xF),
    PgTsDict => ("pg_catalog", "pg_ts_dict", Table, i64::from(dependencies::TEXT_SEARCH_DICTIONARY_CLASS), 104, 2193; 10_068, 10_067, 0x1F),
    PgTsParser => ("pg_catalog", "pg_ts_parser", Table, i64::from(dependencies::TEXT_SEARCH_PARSER_CLASS), 105, 2209; 10_070, 10_069, 0xFF),
    PgTsTemplate => ("pg_catalog", "pg_ts_template", Table, i64::from(dependencies::TEXT_SEARCH_TEMPLATE_CLASS), 106, 2225; 10_072, 10_071, 0x1F),
    PgLargeObject => ("pg_catalog", "pg_largeobject", Table, i64::from(dependencies::LARGE_OBJECT_CLASS), 116, 2385; 10_025, 10_024, 0x7),
    PgParameterACL => ("pg_catalog", "pg_parameter_acl", Table, i64::from(super::dependencies::PARAMETER_ACL_CLASS), 119, 2433; 10_097, 10_096, 0x3),
    PgPolicy => ("pg_catalog", "pg_policy", Table, i64::from(super::dependencies::POLICY_CLASS), 122, 2481; 10_084, 10_083, 0x3F),
    PgPolicies => ("pg_catalog", "pg_policies", View, 12018, 123, 2497; 12_020, 12_019, 0x0),
    PgStatActivity => ("pg_catalog", "pg_stat_activity", View, 12226, 129, 2609; 12_228, 12_227, 0x0),
    PgStatSSL => ("pg_catalog", "pg_stat_ssl", View, 12253, 130, 2545; 12_255, 12_254, 0x0),
    PgStatGSSAPI => ("pg_catalog", "pg_stat_gssapi", View, 12257, 126, 2561; 12_259, 12_258, 0x0),
    PgShmemAllocations => ("pg_catalog", "pg_shmem_allocations", View, 12134, 127, 2577; 12_136, 12_135, 0x0),
    PgShmemAllocationsNUMA => ("pg_catalog", "pg_shmem_allocations_numa", View, 12138, 128, 2593; 12_140, 12_139, 0x0),
    PgBackendMemoryContexts => ("pg_catalog", "pg_backend_memory_contexts", View, 12142, 131, 2641; 12_144, 12_143, 0x0),
    PgAIOs => ("pg_catalog", "pg_aios", View, 12355, 132, 2657; 12_357, 12_356, 0x0),
    PgStatProgressCopy => ("pg_catalog", "pg_stat_progress_copy", View, 12333, 133, 2673; 12_335, 12_334, 0x0),
    PgStatProgressAnalyze => ("pg_catalog", "pg_stat_progress_analyze", View, 12309, 134, 2689; 12_311, 12_310, 0x0),
    PgStatProgressVacuum => ("pg_catalog", "pg_stat_progress_vacuum", View, 12314, 135, 2705; 12_316, 12_315, 0x0),
    PgStatProgressCreateIndex => ("pg_catalog", "pg_stat_progress_create_index", View, 12324, 136, 2721; 12_326, 12_325, 0x0),
    PgStatProgressBaseBackup => ("pg_catalog", "pg_stat_progress_basebackup", View, 12329, 137, 2737; 12_331, 12_330, 0x0),
    PgStatProgressCluster => ("pg_catalog", "pg_stat_progress_cluster", View, 12319, 138, 2753; 12_321, 12_320, 0x0),
    PgConfig => ("pg_catalog", "pg_config", View, 12130, 139, 2765; 12_132, 12_131, 0x0),
    PgFileSettings => ("pg_catalog", "pg_file_settings", View, 12110, 140, 2767; 12_112, 12_111, 0x0),
    PgHBAFileRules => ("pg_catalog", "pg_hba_file_rules", View, 12114, 141, 2774; 12_116, 12_115, 0x0),
    PgIdentFileMappings => ("pg_catalog", "pg_ident_file_mappings", View, 12118, 142, 2785; 12_120, 12_119, 0x0),
    PgStatisticExt => ("pg_catalog", "pg_statistic_ext", Table, i64::from(dependencies::STATISTIC_EXT_CLASS), 143, 2792; 10_031, 10_030, 0xBF),
    PgStatisticExtData => ("pg_catalog", "pg_statistic_ext_data", Table, 3429, 147, 2805; 10_033, 10_032, 0x03),
    PgStatsExt => ("pg_catalog", "pg_stats_ext", View, 12058, 148, 2811; 12_060, 12_059, 0x0),
    PgStatsExtExprs => ("pg_catalog", "pg_stats_ext_exprs", View, 12063, 149, 2826; 12_065, 12_064, 0x0),
    PgStatUserFunctions => ("pg_catalog", "pg_stat_user_functions", View, 12279, 151, 2845; 12_281, 12_280, 0x0),
    PgStatXactUserFunctions => ("pg_catalog", "pg_stat_xact_user_functions", View, 12284, 152, 2851; 12_286, 12_285, 0x0),
    PgStatAllTables => ("pg_catalog", "pg_stat_all_tables", View, 12146, 153, 2857; 12_148, 12_147, 0x0),
    PgStatSysTables => ("pg_catalog", "pg_stat_sys_tables", View, 12156, 154, 2887; 12_158, 12_157, 0x0),
    PgStatUserTables => ("pg_catalog", "pg_stat_user_tables", View, 12165, 155, 2917; 12_167, 12_166, 0x0),
    PgStatXactAllTables => ("pg_catalog", "pg_stat_xact_all_tables", View, 12151, 156, 2947; 12_153, 12_152, 0x0),
    PgStatXactSysTables => ("pg_catalog", "pg_stat_xact_sys_tables", View, 12161, 157, 2959; 12_163, 12_162, 0x0),
    PgStatXactUserTables => ("pg_catalog", "pg_stat_xact_user_tables", View, 12170, 158, 2971; 12_172, 12_171, 0x0),
    PgStatAllIndexes => ("pg_catalog", "pg_stat_all_indexes", View, 12187, 159, 2983; 12_189, 12_188, 0x0),
    PgStatSysIndexes => ("pg_catalog", "pg_stat_sys_indexes", View, 12192, 160, 2992; 12_194, 12_193, 0x0),
    PgStatUserIndexes => ("pg_catalog", "pg_stat_user_indexes", View, 12196, 161, 3001; 12_198, 12_197, 0x0),
    PgStatIOAllTables => ("pg_catalog", "pg_statio_all_tables", View, 12174, 162, 3010; 12_176, 12_175, 0x0),
    PgStatIOSysTables => ("pg_catalog", "pg_statio_sys_tables", View, 12179, 163, 3021; 12_181, 12_180, 0x0),
    PgStatIOUserTables => ("pg_catalog", "pg_statio_user_tables", View, 12183, 164, 3032; 12_185, 12_184, 0x0),
    PgStatIOAllIndexes => ("pg_catalog", "pg_statio_all_indexes", View, 12200, 165, 3043; 12_202, 12_201, 0x0),
    PgStatIOSysIndexes => ("pg_catalog", "pg_statio_sys_indexes", View, 12205, 166, 3050; 12_207, 12_206, 0x0),
    PgStatIOUserIndexes => ("pg_catalog", "pg_statio_user_indexes", View, 12209, 167, 3057; 12_211, 12_210, 0x0),
    PgStatIOAllSequences => ("pg_catalog", "pg_statio_all_sequences", View, 12213, 168, 3064; 12_215, 12_214, 0x0),
    PgStatIOSysSequences => ("pg_catalog", "pg_statio_sys_sequences", View, 12218, 169, 3069; 12_220, 12_219, 0x0),
    PgStatIOUserSequences => ("pg_catalog", "pg_statio_user_sequences", View, 12222, 170, 3074; 12_224, 12_223, 0x0),
    PgStatDatabase => ("pg_catalog", "pg_stat_database", View, 12270, 171, 3079; 12_272, 12_271, 0x0),
    PgStatDatabaseConflicts => ("pg_catalog", "pg_stat_database_conflicts", View, 12275, 172, 3109; 12_277, 12_276, 0x0),
    PgStatSLRU => ("pg_catalog", "pg_stat_slru", View, 12236, 173, 3117; 12_238, 12_237, 0x0),
    PgStatRecoveryPrefetch => ("pg_catalog", "pg_stat_recovery_prefetch", View, 12244, 174, 3126; 12_246, 12_245, 0x0),
    PgStatArchiver => ("pg_catalog", "pg_stat_archiver", View, 12289, 175, 3136; 12_291, 12_290, 0x0),
    PgStatBackgroundWriter => ("pg_catalog", "pg_stat_bgwriter", View, 12293, 176, 3143; 12_295, 12_294, 0x0),
    PgStatCheckpointer => ("pg_catalog", "pg_stat_checkpointer", View, 12297, 177, 3147; 12_299, 12_298, 0x0),
    PgStatIO => ("pg_catalog", "pg_stat_io", View, 12301, 178, 3158; 12_303, 12_302, 0x0),
    PgStatWAL => ("pg_catalog", "pg_stat_wal", View, 12305, 179, 3178; 12_307, 12_306, 0x0),
    PgPublication => ("pg_catalog", "pg_publication", Table, i64::from(dependencies::PUBLICATION_CLASS), 88, 1913; 10107, 10106, 0x3FF),
    PgPublicationNamespace => ("pg_catalog", "pg_publication_namespace", Table, i64::from(dependencies::PUBLICATION_NAMESPACE_CLASS), 183, 3195; 10109, 10108, 0x7),
    PgPublicationRel => ("pg_catalog", "pg_publication_rel", Table, i64::from(dependencies::PUBLICATION_RELATION_CLASS), 186, 3201; 10111, 10110, 0x7),
    PgPublicationTables => ("pg_catalog", "pg_publication_tables", View, 12068, 190, 3210; 12070, 12069, 0x0),
    PgSubscription => ("pg_catalog", "pg_subscription", Table, i64::from(dependencies::SUBSCRIPTION_CLASS), 89, 1937; 6101, 10112, super::subscriptions::SubscriptionAttribute::REQUIRED),
    PgStatSubscription => ("pg_catalog", "pg_stat_subscription", View, 12248, 199, 3232; 12250, 12249, 0x0),
    PgStatSubscriptionStats => ("pg_catalog", "pg_stat_subscription_stats", View, 12347, 200, 3243; 12349, 12348, 0x0),
    PgStatReplication => ("pg_catalog", "pg_stat_replication", View, 12231, 203, 3286; 12233, 12232, 0x0),
    PgStatWALReceiver => ("pg_catalog", "pg_stat_wal_receiver", View, 12240, 204, 3306; 12242, 12241, 0x0),
    PgReplicationSlots => ("pg_catalog", "pg_replication_slots", View, 12261, 201, 3255; 12263, 12262, 0x0),
    PgStatReplicationSlots => ("pg_catalog", "pg_stat_replication_slots", View, 12266, 202, 3276; 12268, 12267, 0x0),
    PgSubscriptionRel => ("pg_catalog", "pg_subscription_rel", Table, 6102, 197, 3226; 10114, 10113, 0x7),
    PgReplicationOrigin => ("pg_catalog", "pg_replication_origin", Table, i64::from(dependencies::REPLICATION_ORIGIN_CLASS), 191, 3215; 10086, 10085, 0x3),
    PgReplicationOriginStatus => ("pg_catalog", "pg_replication_origin_status", View, 12343, 194, 3219; 12345, 12344, 0x0),
}

#[derive(Clone, Copy)]
pub struct SystemCatalogDescriptor {
    pub relation: VirtualRelation,
    pub row_type: u32,
    pub array_type: u32,
    pub required_columns: usize,
}

impl SystemCatalogDescriptor {
    pub fn relation_oids(&self) -> super::relation_oids::RelationCatalogOids {
        super::relation_oids::RelationCatalogOids {
            relation: u32::try_from(self.relation.oid()).expect("catalog relation OID"),
            row_type: Some(self.row_type),
            array_type: Some(self.array_type),
            rule: None,
        }
    }

    /// Whether a zero-based attribute is declared NOT NULL, including required attributes that follow a nullable one.
    #[must_use]
    pub fn attribute_is_required(&self, index: usize) -> bool {
        self.relation
            .required_attribute_mask()
            .map_or(index < self.required_columns, |mask| {
                index < u64::BITS as usize && mask & (1_u64 << index) != 0
            })
    }
}

/// Catalog row descriptors from the same declarations that expose the virtual relations.
pub fn catalog_descriptors() -> impl Iterator<Item = &'static SystemCatalogDescriptor> {
    VirtualRelation::ALL
        .iter()
        .filter_map(|relation| relation.row_descriptor())
}

impl VirtualRelation {
    pub const fn progress_view(self) -> Option<super::backend_progress::view::View> {
        match self {
            Self::PgStatProgressCopy => Some(super::backend_progress::copy::VIEW),
            Self::PgStatProgressAnalyze => Some(super::backend_progress::analyze::VIEW),
            Self::PgStatProgressCluster => Some(super::backend_progress::cluster::VIEW),
            Self::PgStatProgressVacuum => Some(super::backend_progress::vacuum::VIEW),
            Self::PgStatProgressCreateIndex => Some(super::backend_progress::create_index::VIEW),
            Self::PgStatProgressBaseBackup => Some(super::backend_progress::base_backup::VIEW),
            _ => None,
        }
    }

    pub const fn activity_view(self) -> Option<super::backend_activity::ActivityView> {
        use super::backend_activity::ActivityView;
        match self {
            Self::PgStatActivity => Some(ActivityView::Activity),
            Self::PgStatSSL => Some(ActivityView::SSL),
            Self::PgStatGSSAPI => Some(ActivityView::GSSAPI),
            _ => None,
        }
    }
    /// Shared `PostgreSQL` catalogs reside in the `pg_global` tablespace with their indexes.
    pub const fn is_shared_catalog(self) -> bool {
        matches!(
            self,
            Self::PgDatabaseRoleSetting
                | Self::PgReplicationOrigin
                | Self::PgSubscription
                | Self::PgShDescription
                | Self::PgTablespace
                | Self::PgShSecLabel
                | Self::PgDatabase
                | Self::PgAuthid
                | Self::PgAuthMembers
                | Self::PgShdepend
                | Self::PgParameterACL
        )
    }

    /// Bootstrap table text is ordered with the C collation, including columns whose SQL type normally uses the database default.
    pub fn attribute_collation(self, column: &str, ty: &crate::ColumnType) -> i64 {
        let oid = super::type_metadata::pg_type_collation_oid(ty);
        let catalog_column =
            self.namespace() == "pg_catalog" && self.relation_kind() == RelationKind::Table;
        let view_column = matches!(
            (self, column),
            (Self::PgUserMappings, _)
                | (Self::PgShadow, "passwd" | "useconfig")
                | (Self::PgUser, "useconfig")
                | (Self::PgRoles, "rolconfig")
                | (Self::PgSecLabels, "objname" | "provider" | "label")
                | (Self::PgPolicies, "roles" | "qual" | "with_check")
        );
        if oid != 0 && (catalog_column || view_column) {
            return i64::from(super::collations::C_COLLATION_OID);
        }
        oid
    }

    pub fn qualified_name(self) -> String {
        format!("{}.{}", self.namespace(), self.name())
    }

    pub fn from_qualified_name(name: &str) -> Option<Self> {
        let reference = uqa_core::RelationIdentity::borrowed_reference(name)?;
        let schema = reference.schema?;
        Self::ALL.iter().copied().find(|relation| {
            schema == uqa_core::RelationName::decoded(relation.namespace())
                && reference.name == uqa_core::RelationName::decoded(relation.name())
        })
    }

    pub const fn accepts_row_lock(self) -> bool {
        self.tuple_key_columns().is_some()
    }

    /// Identity of one projected catalog tuple. Dependency catalogs use their complete edge, as retained by the dependency graph.
    pub const fn tuple_key_columns(self) -> Option<&'static [&'static str]> {
        match self {
            Self::PgNamespace
            | Self::PgClass
            | Self::PgAttrdef
            | Self::PgConstraint
            | Self::PgTrigger
            | Self::PgEventTrigger
            | Self::PgRewrite
            | Self::PgType
            | Self::PgCast
            | Self::PgConversion
            | Self::PgTsConfig
            | Self::PgTsDict
            | Self::PgTsParser
            | Self::PgTsTemplate
            | Self::PgTransform
            | Self::PgOperator
            | Self::PgAmop
            | Self::PgAmproc
            | Self::PgOpclass
            | Self::PgOpfamily
            | Self::PgAm
            | Self::PgEnum
            | Self::PgProc
            | Self::PgLanguage
            | Self::PgExtension
            | Self::PgForeignDataWrapper
            | Self::PgForeignServer
            | Self::PgUserMapping
            | Self::PgDatabase
            | Self::PgTablespace
            | Self::PgAuthid
            | Self::PgAuthMembers
            | Self::PgDefaultACL
            | Self::PgParameterACL
            | Self::PgLargeObjectMetadata
            | Self::PgPublication
            | Self::PgSubscription
            | Self::PgPublicationRel
            | Self::PgPublicationNamespace
            | Self::PgStatisticExt
            | Self::PgCollation
            | Self::PgPolicy => Some(&["oid"]),
            Self::PgSubscriptionRel => Some(&["srrelid", "srsubid"]),
            Self::PgReplicationOrigin => Some(&["roident"]),
            Self::PgLargeObject => Some(&["loid", "pageno"]),
            Self::PgInherits => Some(&["inhrelid", "inhseqno"]),
            Self::PgTsConfigMap => Some(&["mapcfg", "maptokentype", "mapseqno"]),
            Self::PgPartitionedTable => Some(&["partrelid"]),
            Self::PgAttribute => Some(&["attrelid", "attnum"]),
            Self::PgIndex => Some(&["indexrelid"]),
            Self::PgRange => Some(&["rngtypid"]),
            Self::PgAggregate => Some(&["aggfnoid"]),
            Self::PgForeignTable => Some(&["ftrelid"]),
            Self::PgDatabaseRoleSetting => Some(&["setdatabase", "setrole"]),
            Self::PgSecLabel => Some(&["objoid", "classoid", "objsubid", "provider"]),
            Self::PgShSecLabel => Some(&["objoid", "classoid", "provider"]),
            Self::PgShDescription => Some(&["objoid", "classoid"]),
            Self::PgInitPrivs | Self::PgDescription => Some(&["objoid", "classoid", "objsubid"]),
            Self::PgStatisticExtData => Some(&["stxoid", "stxdinherit"]),
            Self::PgStatistic => Some(&["starelid", "staattnum", "stainherit"]),
            Self::PgSequence => Some(&["seqrelid"]),
            Self::PgDepend => Some(&[
                "classid",
                "objid",
                "objsubid",
                "refclassid",
                "refobjid",
                "refobjsubid",
                "deptype",
            ]),
            Self::PgShdepend => Some(&[
                "dbid",
                "classid",
                "objid",
                "objsubid",
                "refclassid",
                "refobjid",
                "deptype",
            ]),
            Self::AGGraph => Some(&["graphid"]),
            Self::AGLabel => Some(&["graph", "id"]),
            _ => None,
        }
    }

    pub const fn kind(self) -> &'static str {
        self.relation_kind().description()
    }

    pub const fn statistics_record(self) -> Option<super::record_function::CatalogRecord> {
        use super::record_function::CatalogRecord;
        match self {
            Self::PgStatSLRU => Some(CatalogRecord::SLRU),
            Self::PgStatRecoveryPrefetch => Some(CatalogRecord::RecoveryPrefetch),
            Self::PgStatArchiver => Some(CatalogRecord::Archiver),
            Self::PgStatIO => Some(CatalogRecord::IO),
            Self::PgStatWAL => Some(CatalogRecord::WAL),
            _ => None,
        }
    }

    pub const fn configuration_view(
        self,
    ) -> Option<super::server_configuration::ConfigurationView> {
        use super::server_configuration::ConfigurationView;
        match self {
            Self::PgConfig => Some(ConfigurationView::Build),
            Self::PgFileSettings => Some(ConfigurationView::FileSettings),
            Self::PgHBAFileRules => Some(ConfigurationView::HBAFileRules),
            Self::PgIdentFileMappings => Some(ConfigurationView::IdentFileMappings),
            _ => None,
        }
    }

    pub const fn shared_memory_view(self) -> Option<super::shared_memory::SharedMemoryView> {
        use super::shared_memory::SharedMemoryView;
        match self {
            Self::PgShmemAllocations => Some(SharedMemoryView::Allocations),
            Self::PgShmemAllocationsNUMA => Some(SharedMemoryView::NUMA),
            _ => None,
        }
    }

    /// Bootstrap views that project the OUT parameters of one built-in function.
    pub const fn record_function_view(self) -> Option<RecordFunctionView> {
        if let Some(view) = self.progress_view() {
            return Some(RecordFunctionView {
                routine: super::backend_progress::ROUTINE,
                alias: "s",
                columns: super::backend_progress::NAMES
                    .split_at(super::backend_progress::ROUTINE.argument_types.len())
                    .1,
                projection: RecordProjection::Progress(view),
            });
        }
        if let Some(record) = self.statistics_record() {
            let routine = record.identity();
            return Some(RecordFunctionView {
                routine,
                alias: routine.name,
                columns: record.output_names(),
                projection: RecordProjection::Fields,
            });
        }
        if let Some(view) = self.configuration_view() {
            let fields = view.fields();
            return Some(RecordFunctionView {
                routine: fields.routine,
                alias: view.alias(),
                columns: fields.names,
                projection: RecordProjection::Fields,
            });
        }
        if let Some(fields) = self.observation_fields() {
            return Some(RecordFunctionView {
                routine: fields.routine,
                alias: fields.routine.name,
                columns: fields.names,
                projection: RecordProjection::Fields,
            });
        }
        match self {
            Self::PgBackendMemoryContexts => Some(RecordFunctionView {
                routine: super::backend_memory_contexts::ROUTINE,
                alias: super::backend_memory_contexts::ROUTINE.name,
                columns: super::backend_memory_contexts::NAMES,
                projection: RecordProjection::Fields,
            }),
            Self::PgLocks => Some(RecordFunctionView {
                routine: super::lock_status::ROUTINE,
                alias: "l",
                columns: super::lock_status::NAMES,
                projection: RecordProjection::Fields,
            }),
            Self::PgWaitEvents => Some(RecordFunctionView {
                routine: super::wait_events::ROUTINE,
                alias: super::wait_events::ROUTINE.name,
                columns: &super::wait_events::NAMES,
                projection: RecordProjection::Fields,
            }),
            other => match other.activity_view() {
                Some(activity) => Some(RecordFunctionView {
                    routine: super::backend_activity::ROUTINE,
                    alias: "s",
                    columns: super::backend_activity::ALL_NAMES.split_at(1).1,
                    projection: RecordProjection::Activity(activity),
                }),
                None => None,
            },
        }
    }

    pub(super) const fn observation_fields(
        self,
    ) -> Option<&'static super::record_function::fields::Fields> {
        if let Some(view) = self.shared_memory_view() {
            return Some(view.fields());
        }
        match self {
            Self::PgAIOs => Some(&super::record_function::fields::ACTIVE_IO),
            Self::PgReplicationOriginStatus => {
                Some(&super::record_function::fields::REPLICATION_ORIGIN_STATUS)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum RecordProjection {
    Fields,
    Activity(super::backend_activity::ActivityView),
    Progress(super::backend_progress::view::View),
}

/// The retained range alias and OUT columns of a view over a set-returning function.
pub struct RecordFunctionView {
    pub routine: super::security::builtin_routines::BuiltinRoutineIdentity,
    pub(crate) alias: &'static str,
    pub(crate) columns: &'static [&'static str],
    pub(crate) projection: RecordProjection,
}

/// Resolve SQL spelling among virtual definitions. Catalog-aware consumers must also stop at earlier physical relations in the effective namespace.
pub fn resolve_virtual_relation(search_path: &[String], name: &str) -> Option<VirtualRelation> {
    let names = crate::parse_regobject_name(name)?;
    match names.as_slice() {
        [schema, name] => VirtualRelation::at(schema, name),
        [name] => {
            if !search_path.iter().any(|schema| schema == "pg_catalog") {
                if let Some(relation) = VirtualRelation::at("pg_catalog", name) {
                    return Some(relation);
                }
            }
            search_path
                .iter()
                .find_map(|schema| VirtualRelation::at(schema, name))
        }
        _ => None,
    }
}
