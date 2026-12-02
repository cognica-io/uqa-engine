//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared names and OIDs for implemented virtual catalog relations.

macro_rules! virtual_relations {
    ($($variant:ident => ($schema:literal, $name:literal, $oid:expr)),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum VirtualRelation { $($variant),* }

        impl VirtualRelation {
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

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
    InformationSchemaCatalogName => ("information_schema", "information_schema_catalog_name", 13313),
    InformationSchemata => ("information_schema", "schemata", 13467),
    InformationTables => ("information_schema", "tables", 13510),
    InformationColumns => ("information_schema", "columns", 13381),
    InformationColumnPrivileges => ("information_schema", "column_privileges", 13371),
    InformationRoleColumnGrants => ("information_schema", "role_column_grants", 13429),
    InformationViews => ("information_schema", "views", 13568),
    InformationRoutines => ("information_schema", "routines", 13462),
    InformationSequences => ("information_schema", "sequences", 13471),
    InformationTableConstraints => ("information_schema", "table_constraints", 13496),
    InformationCheckConstraints => ("information_schema", "check_constraints", 13346),
    InformationDomainConstraints => ("information_schema", "domain_constraints", 13396),
    InformationConstraintColumnUsage => ("information_schema", "constraint_column_usage", 13386),
    InformationConstraintTableUsage => ("information_schema", "constraint_table_usage", 13391),
    InformationKeyColumnUsage => ("information_schema", "key_column_usage", 13414),
    PgNamespace => ("pg_catalog", "pg_namespace", 2615),
    PgClass => ("pg_catalog", "pg_class", 1259),
    PgInherits => ("pg_catalog", "pg_inherits", 2611),
    PgPartitionedTable => ("pg_catalog", "pg_partitioned_table", 3350),
    PgAttribute => ("pg_catalog", "pg_attribute", 1249),
    PgAttrdef => ("pg_catalog", "pg_attrdef", 2604),
    PgConstraint => ("pg_catalog", "pg_constraint", 2606),
    PgIndex => ("pg_catalog", "pg_index", 2610),
    PgTrigger => ("pg_catalog", "pg_trigger", 2620),
    PgRewrite => ("pg_catalog", "pg_rewrite", 2618),
    PgRules => ("pg_catalog", "pg_rules", 12023),
    PgTables => ("pg_catalog", "pg_tables", 12033),
    PgViews => ("pg_catalog", "pg_views", 12028),
    PgIndexes => ("pg_catalog", "pg_indexes", 12043),
    PgType => ("pg_catalog", "pg_type", 1247),
    PgCast => ("pg_catalog", "pg_cast", 2605),
    PgConversion => ("pg_catalog", "pg_conversion", 2607),
    PgTransform => ("pg_catalog", "pg_transform", 3576),
    PgOperator => ("pg_catalog", "pg_operator", 2617),
    PgAmop => ("pg_catalog", "pg_amop", 2602),
    PgAmproc => ("pg_catalog", "pg_amproc", 2603),
    PgOpclass => ("pg_catalog", "pg_opclass", 2616),
    PgOpfamily => ("pg_catalog", "pg_opfamily", 2753),
    PgAm => ("pg_catalog", "pg_am", 2601),
    PgRange => ("pg_catalog", "pg_range", 3541),
    PgEnum => ("pg_catalog", "pg_enum", 3501),
    PgProc => ("pg_catalog", "pg_proc", 1255),
    PgAggregate => ("pg_catalog", "pg_aggregate", 2600),
    PgLanguage => ("pg_catalog", "pg_language", 2612),
    PgExtension => ("pg_catalog", "pg_extension", 3079),
    PgAvailableExtensions => ("pg_catalog", "pg_available_extensions", 12081),
    PgAvailableExtensionVersions => ("pg_catalog", "pg_available_extension_versions", 12085),
    PgForeignDataWrapper => ("pg_catalog", "pg_foreign_data_wrapper", 2328),
    PgForeignServer => ("pg_catalog", "pg_foreign_server", 1417),
    PgUserMapping => ("pg_catalog", "pg_user_mapping", 1418),
    PgUserMappings => ("pg_catalog", "pg_user_mappings", 12338),
    PgForeignTable => ("pg_catalog", "pg_foreign_table", 3118),
    PgDbRoleSetting => ("pg_catalog", "pg_db_role_setting", 2964),
    PgDatabase => ("pg_catalog", "pg_database", 1262),
    PgAuthid => ("pg_catalog", "pg_authid", 1260),
    PgAuthMembers => ("pg_catalog", "pg_auth_members", 1261),
    PgDefaultAcl => ("pg_catalog", "pg_default_acl", 826),
    PgInitPrivs => ("pg_catalog", "pg_init_privs", 3394),
    PgSecLabel => ("pg_catalog", "pg_seclabel", 3596),
    PgShSecLabel => ("pg_catalog", "pg_shseclabel", 3592),
    PgSecLabels => ("pg_catalog", "pg_seclabels", 12099),
    PgRoles => ("pg_catalog", "pg_roles", 12000),
    PgUser => ("pg_catalog", "pg_user", 12014),
    PgShadow => ("pg_catalog", "pg_shadow", 12005),
    PgGroup => ("pg_catalog", "pg_group", 12010),
    PgStatistic => ("pg_catalog", "pg_statistic", 2619),
    PgStats => ("pg_catalog", "pg_stats", 12053),
    PgSettings => ("pg_catalog", "pg_settings", 12104),
    PgTimezoneAbbrevs => ("pg_catalog", "pg_timezone_abbrevs", 12122),
    PgTimezoneNames => ("pg_catalog", "pg_timezone_names", 12126),
    PgPreparedStatements => ("pg_catalog", "pg_prepared_statements", 12095),
    PgLocks => ("pg_catalog", "pg_locks", 12073),
    PgWaitEvents => ("pg_catalog", "pg_wait_events", 12351),
    PgCursors => ("pg_catalog", "pg_cursors", 12077),
    PgDescription => ("pg_catalog", "pg_description", 2609),
    PgShDescription => ("pg_catalog", "pg_shdescription", 2396),
    PgTablespace => ("pg_catalog", "pg_tablespace", 1213),
    PgDepend => ("pg_catalog", "pg_depend", 2608),
    PgShdepend => ("pg_catalog", "pg_shdepend", 1214),
    PgMatviews => ("pg_catalog", "pg_matviews", 12038),
    PgCollation => ("pg_catalog", "pg_collation", 3456),
    PgSequence => ("pg_catalog", "pg_sequence", 2224),
    PgSequences => ("pg_catalog", "pg_sequences", 12048),
    AgGraph => ("ag_catalog", "ag_graph", super::oids::relation_oid("relation", "ag_catalog", "ag_graph")),
    AgLabel => ("ag_catalog", "ag_label", super::oids::relation_oid("relation", "ag_catalog", "ag_label")),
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
            | Self::PgCollation => Some(&["oid"]),
            Self::PgInherits => Some(&["inhrelid", "inhseqno"]),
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
