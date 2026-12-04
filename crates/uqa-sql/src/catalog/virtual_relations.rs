//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared names and OIDs for implemented virtual catalog relations.

macro_rules! virtual_relations {
    ($($variant:ident => ($schema:literal, $name:literal, $oid:expr, $row:literal, $attributes:literal)),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum VirtualRelation { $($variant),* }

        impl VirtualRelation {
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            pub(crate) const fn bootstrap_heap_offsets(self) -> (u16, u16) {
                match self { $(Self::$variant => ($row, $attributes)),* }
            }

            pub const fn namespace(self) -> &'static str {
                match self { $(Self::$variant => $schema),* }
            }

            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name),* }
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

virtual_relations! {
    InformationSchemaCatalogName => ("information_schema", "information_schema_catalog_name", 13313, 1, 1),
    InformationSchemata => ("information_schema", "schemata", 13467, 2, 17),
    InformationTables => ("information_schema", "tables", 13510, 3, 33),
    InformationColumns => ("information_schema", "columns", 13381, 4, 57),
    InformationColumnPrivileges => ("information_schema", "column_privileges", 13371, 5, 113),
    InformationRoleColumnGrants => ("information_schema", "role_column_grants", 13429, 6, 129),
    InformationViews => ("information_schema", "views", 13568, 7, 145),
    InformationRoutines => ("information_schema", "routines", 13462, 8, 169),
    InformationSequences => ("information_schema", "sequences", 13471, 9, 265),
    InformationTableConstraints => ("information_schema", "table_constraints", 13496, 10, 289),
    InformationCheckConstraints => ("information_schema", "check_constraints", 13346, 11, 313),
    InformationDomainConstraints => ("information_schema", "domain_constraints", 13396, 12, 329),
    InformationConstraintColumnUsage => ("information_schema", "constraint_column_usage", 13386, 13, 345),
    InformationConstraintTableUsage => ("information_schema", "constraint_table_usage", 13391, 14, 361),
    InformationKeyColumnUsage => ("information_schema", "key_column_usage", 13414, 15, 377),
    PgNamespace => ("pg_catalog", "pg_namespace", 2615, 16, 401),
    PgClass => ("pg_catalog", "pg_class", 1259, 17, 417),
    PgInherits => ("pg_catalog", "pg_inherits", 2611, 18, 465),
    PgPartitionedTable => ("pg_catalog", "pg_partitioned_table", 3350, 19, 481),
    PgAttribute => ("pg_catalog", "pg_attribute", 1249, 20, 497),
    PgAttrdef => ("pg_catalog", "pg_attrdef", 2604, 21, 537),
    PgConstraint => ("pg_catalog", "pg_constraint", 2606, 22, 553),
    PgIndex => ("pg_catalog", "pg_index", 2610, 23, 593),
    PgTrigger => ("pg_catalog", "pg_trigger", 2620, 24, 625),
    PgRewrite => ("pg_catalog", "pg_rewrite", 2618, 25, 657),
    PgRules => ("pg_catalog", "pg_rules", 12023, 26, 673),
    PgTables => ("pg_catalog", "pg_tables", 12033, 27, 689),
    PgViews => ("pg_catalog", "pg_views", 12028, 28, 705),
    PgIndexes => ("pg_catalog", "pg_indexes", 12043, 29, 721),
    PgType => ("pg_catalog", "pg_type", 1247, 30, 737),
    PgCast => ("pg_catalog", "pg_cast", 2605, 31, 777),
    PgConversion => ("pg_catalog", "pg_conversion", 2607, 32, 793),
    PgTransform => ("pg_catalog", "pg_transform", 3576, 33, 809),
    PgOperator => ("pg_catalog", "pg_operator", 2617, 34, 825),
    PgAmop => ("pg_catalog", "pg_amop", 2602, 35, 849),
    PgAmproc => ("pg_catalog", "pg_amproc", 2603, 36, 873),
    PgOpclass => ("pg_catalog", "pg_opclass", 2616, 37, 889),
    PgOpfamily => ("pg_catalog", "pg_opfamily", 2753, 38, 913),
    PgAm => ("pg_catalog", "pg_am", 2601, 39, 929),
    PgRange => ("pg_catalog", "pg_range", 3541, 40, 945),
    PgEnum => ("pg_catalog", "pg_enum", 3501, 41, 961),
    PgProc => ("pg_catalog", "pg_proc", 1255, 42, 977),
    PgAggregate => ("pg_catalog", "pg_aggregate", 2600, 43, 1017),
    PgLanguage => ("pg_catalog", "pg_language", 2612, 44, 1049),
    PgExtension => ("pg_catalog", "pg_extension", 3079, 45, 1073),
    PgAvailableExtensions => ("pg_catalog", "pg_available_extensions", 12081, 46, 1089),
    PgAvailableExtensionVersions => ("pg_catalog", "pg_available_extension_versions", 12085, 47, 1105),
    PgForeignDataWrapper => ("pg_catalog", "pg_foreign_data_wrapper", 2328, 48, 1129),
    PgForeignServer => ("pg_catalog", "pg_foreign_server", 1417, 49, 1145),
    PgUserMapping => ("pg_catalog", "pg_user_mapping", 1418, 50, 1161),
    PgUserMappings => ("pg_catalog", "pg_user_mappings", 12338, 51, 1177),
    PgForeignTable => ("pg_catalog", "pg_foreign_table", 3118, 52, 1193),
    PgDbRoleSetting => ("pg_catalog", "pg_db_role_setting", 2964, 53, 1209),
    PgDatabase => ("pg_catalog", "pg_database", 1262, 54, 1225),
    PgAuthid => ("pg_catalog", "pg_authid", 1260, 55, 1257),
    PgAuthMembers => ("pg_catalog", "pg_auth_members", 1261, 56, 1281),
    PgDefaultAcl => ("pg_catalog", "pg_default_acl", 826, 57, 1297),
    PgInitPrivs => ("pg_catalog", "pg_init_privs", 3394, 58, 1313),
    PgSecLabel => ("pg_catalog", "pg_seclabel", 3596, 59, 1329),
    PgShSecLabel => ("pg_catalog", "pg_shseclabel", 3592, 60, 1345),
    PgSecLabels => ("pg_catalog", "pg_seclabels", 12099, 61, 1361),
    PgRoles => ("pg_catalog", "pg_roles", 12000, 62, 1377),
    PgUser => ("pg_catalog", "pg_user", 12014, 63, 1401),
    PgShadow => ("pg_catalog", "pg_shadow", 12005, 64, 1425),
    PgGroup => ("pg_catalog", "pg_group", 12010, 65, 1449),
    PgStatistic => ("pg_catalog", "pg_statistic", 2619, 66, 1465),
    PgStats => ("pg_catalog", "pg_stats", 12053, 67, 1505),
    PgSettings => ("pg_catalog", "pg_settings", 12104, 68, 1537),
    PgTimezoneAbbrevs => ("pg_catalog", "pg_timezone_abbrevs", 12122, 69, 1569),
    PgTimezoneNames => ("pg_catalog", "pg_timezone_names", 12126, 70, 1585),
    PgPreparedStatements => ("pg_catalog", "pg_prepared_statements", 12095, 71, 1601),
    PgLocks => ("pg_catalog", "pg_locks", 12073, 72, 1617),
    PgWaitEvents => ("pg_catalog", "pg_wait_events", 12351, 73, 1641),
    PgCursors => ("pg_catalog", "pg_cursors", 12077, 74, 1657),
    PgDescription => ("pg_catalog", "pg_description", 2609, 75, 1673),
    PgShDescription => ("pg_catalog", "pg_shdescription", 2396, 76, 1689),
    PgTablespace => ("pg_catalog", "pg_tablespace", 1213, 77, 1705),
    PgDepend => ("pg_catalog", "pg_depend", 2608, 78, 1721),
    PgShdepend => ("pg_catalog", "pg_shdepend", 1214, 79, 1737),
    PgMatviews => ("pg_catalog", "pg_matviews", 12038, 80, 1753),
    PgCollation => ("pg_catalog", "pg_collation", 3456, 81, 1769),
    PgSequence => ("pg_catalog", "pg_sequence", 2224, 82, 1793),
    PgSequences => ("pg_catalog", "pg_sequences", 12048, 83, 1809),
    AgGraph => ("ag_catalog", "ag_graph", super::oids::relation_oid("relation", "ag_catalog", "ag_graph"), 84, 1833),
    AgLabel => ("ag_catalog", "ag_label", super::oids::relation_oid("relation", "ag_catalog", "ag_label"), 85, 1857),
    PgLargeObjectMetadata => ("pg_catalog", "pg_largeobject_metadata", 2995, 87, 1897),
    PgTsConfig => ("pg_catalog", "pg_ts_config", 3602, 102, 2161),
    PgTsConfigMap => ("pg_catalog", "pg_ts_config_map", 3603, 103, 2177),
    PgTsDict => ("pg_catalog", "pg_ts_dict", 3600, 104, 2193),
    PgTsParser => ("pg_catalog", "pg_ts_parser", 3601, 105, 2209),
    PgTsTemplate => ("pg_catalog", "pg_ts_template", 3764, 106, 2225),
    PgLargeObject => ("pg_catalog", "pg_largeobject", 2613, 116, 2385),
}

pub struct SystemCatalogDescriptor {
    pub relation: VirtualRelation,
    pub row_type: u32,
    pub array_type: u32,
    pub required_columns: usize,
}

impl SystemCatalogDescriptor {
    const SYSTEM_CATALOGS: &'static [Self] = &[
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgLargeObject,
            row_type: 10_025,
            array_type: 10_024,
            required_columns: 3,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgLargeObjectMetadata,
            row_type: 10_023,
            array_type: 10_022,
            required_columns: 2,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgTsConfig,
            row_type: 10_064,
            array_type: 10_063,
            required_columns: 5,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgTsConfigMap,
            row_type: 10_066,
            array_type: 10_065,
            required_columns: 4,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgTsDict,
            row_type: 10_068,
            array_type: 10_067,
            required_columns: 5,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgTsParser,
            row_type: 10_070,
            array_type: 10_069,
            required_columns: 8,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgTsTemplate,
            row_type: 10_072,
            array_type: 10_071,
            required_columns: 5,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgNamespace,
            row_type: 10_047,
            array_type: 10_046,
            required_columns: 3,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgClass,
            row_type: 83,
            array_type: 273,
            required_columns: 31,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgAttribute,
            row_type: 75,
            array_type: 270,
            required_columns: 20,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgCast,
            row_type: 10_043,
            array_type: 10_042,
            required_columns: 6,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgConversion,
            row_type: 10_049,
            array_type: 10_048,
            required_columns: 8,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgTransform,
            row_type: 10_103,
            array_type: 10_102,
            required_columns: 5,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgOperator,
            row_type: 10_009,
            array_type: 10_008,
            required_columns: 15,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgAmop,
            row_type: 10_017,
            array_type: 10_016,
            required_columns: 9,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgAmproc,
            row_type: 10_019,
            array_type: 10_018,
            required_columns: 6,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgOpclass,
            row_type: 10_013,
            array_type: 10_012,
            required_columns: 9,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgOpfamily,
            row_type: 10_011,
            array_type: 10_010,
            required_columns: 5,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgAm,
            row_type: 10_015,
            array_type: 10_014,
            required_columns: 4,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgDefaultAcl,
            row_type: 10_088,
            array_type: 10_087,
            required_columns: 5,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgAggregate,
            row_type: 10_027,
            array_type: 10_026,
            required_columns: 20,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgCollation,
            row_type: 10_095,
            array_type: 10_094,
            required_columns: 7,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgSequence,
            row_type: 10_105,
            array_type: 10_104,
            required_columns: 8,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgStatistic,
            row_type: 10_029,
            array_type: 10_028,
            required_columns: 21,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgInitPrivs,
            row_type: 10_090,
            array_type: 10_089,
            required_columns: 5,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgDbRoleSetting,
            row_type: 10_054,
            array_type: 10_053,
            required_columns: 2,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgTablespace,
            row_type: 10_056,
            array_type: 10_055,
            required_columns: 3,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgShDescription,
            row_type: 10_062,
            array_type: 10_061,
            required_columns: 3,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgSecLabel,
            row_type: 10_092,
            array_type: 10_091,
            required_columns: 5,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgShSecLabel,
            row_type: 4066,
            array_type: 10_093,
            required_columns: 4,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgSecLabels,
            row_type: 12_101,
            array_type: 12_100,
            required_columns: 0,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgShadow,
            row_type: 12_007,
            array_type: 12_006,
            required_columns: 0,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgGroup,
            row_type: 12_012,
            array_type: 12_011,
            required_columns: 0,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgStats,
            row_type: 12_055,
            array_type: 12_054,
            required_columns: 0,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgAvailableExtensions,
            row_type: 12_083,
            array_type: 12_082,
            required_columns: 0,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgAvailableExtensionVersions,
            row_type: 12_087,
            array_type: 12_086,
            required_columns: 0,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgUserMapping,
            row_type: 10_080,
            array_type: 10_079,
            required_columns: 3,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgUserMappings,
            row_type: 12_340,
            array_type: 12_339,
            required_columns: 0,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgLocks,
            row_type: 12_075,
            array_type: 12_074,
            required_columns: 0,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgWaitEvents,
            row_type: 12_353,
            array_type: 12_352,
            required_columns: 0,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgTimezoneAbbrevs,
            row_type: 12_124,
            array_type: 12_123,
            required_columns: 0,
        },
        SystemCatalogDescriptor {
            relation: VirtualRelation::PgTimezoneNames,
            row_type: 12_128,
            array_type: 12_127,
            required_columns: 0,
        },
    ];
}

/// Bootstrap relations with non-null leading attributes and a named composite row type.
pub fn catalog_descriptors() -> impl Iterator<Item = &'static SystemCatalogDescriptor> {
    super::foreign_relations::FOREIGN_CATALOGS
        .iter()
        .chain(SystemCatalogDescriptor::SYSTEM_CATALOGS)
}

impl VirtualRelation {
    /// Shared `PostgreSQL` catalogs reside in the `pg_global` tablespace with their indexes.
    pub const fn is_shared_catalog(self) -> bool {
        matches!(
            self,
            Self::PgDbRoleSetting
                | Self::PgShDescription
                | Self::PgTablespace
                | Self::PgShSecLabel
                | Self::PgDatabase
                | Self::PgAuthid
                | Self::PgAuthMembers
                | Self::PgShdepend
        )
    }

    /// Bootstrap table text is ordered with the C collation, including columns whose SQL type normally uses the database default.
    pub fn attribute_collation(self, column: &str, ty: &crate::ColumnType) -> i64 {
        let oid = super::type_metadata::pg_type_collation_oid(ty);
        let catalog_column = self.namespace() == "pg_catalog" && self.accepts_row_lock();
        let view_column = matches!(
            (self, column),
            (Self::PgUserMappings, _)
                | (Self::PgShadow, "passwd" | "useconfig")
                | (Self::PgUser, "useconfig")
                | (Self::PgRoles, "rolconfig")
                | (Self::PgSecLabels, "objname" | "provider" | "label")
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
            | Self::PgDefaultAcl
            | Self::PgLargeObjectMetadata
            | Self::PgCollation => Some(&["oid"]),
            Self::PgLargeObject => Some(&["loid", "pageno"]),
            Self::PgInherits => Some(&["inhrelid", "inhseqno"]),
            Self::PgTsConfigMap => Some(&["mapcfg", "maptokentype", "mapseqno"]),
            Self::PgPartitionedTable => Some(&["partrelid"]),
            Self::PgAttribute => Some(&["attrelid", "attnum"]),
            Self::PgIndex => Some(&["indexrelid"]),
            Self::PgRange => Some(&["rngtypid"]),
            Self::PgAggregate => Some(&["aggfnoid"]),
            Self::PgForeignTable => Some(&["ftrelid"]),
            Self::PgDbRoleSetting => Some(&["setdatabase", "setrole"]),
            Self::PgSecLabel => Some(&["objoid", "classoid", "objsubid", "provider"]),
            Self::PgShSecLabel => Some(&["objoid", "classoid", "provider"]),
            Self::PgShDescription => Some(&["objoid", "classoid"]),
            Self::PgInitPrivs | Self::PgDescription => Some(&["objoid", "classoid", "objsubid"]),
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
            Self::AgGraph => Some(&["graphid"]),
            Self::AgLabel => Some(&["graph", "id"]),
            _ => None,
        }
    }

    pub const fn kind(self) -> &'static str {
        if self.accepts_row_lock() {
            "table"
        } else {
            "view"
        }
    }

    /// Bootstrap views that project the OUT parameters of one built-in function.
    pub const fn record_function_view(self) -> Option<RecordFunctionView> {
        match self {
            Self::PgLocks => Some(RecordFunctionView {
                routine: super::lock_status::ROUTINE,
                alias: "l",
                columns: super::lock_status::NAMES,
            }),
            Self::PgWaitEvents => Some(RecordFunctionView {
                routine: super::wait_events::ROUTINE,
                alias: super::wait_events::ROUTINE.name,
                columns: &super::wait_events::NAMES,
            }),
            _ => None,
        }
    }
}

/// The retained range alias and OUT columns of a view over a set-returning function.
pub struct RecordFunctionView {
    pub routine: super::security::builtin_routines::BuiltinRoutineIdentity,
    pub(crate) alias: &'static str,
    pub(crate) columns: &'static [&'static str],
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
