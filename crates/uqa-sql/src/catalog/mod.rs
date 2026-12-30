//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 row types for the virtual system-catalog relations implemented by the engine.

use crate::ast::ColumnType;
mod schema_production;
pub(crate) mod work;
use schema_production::CatalogColumnType::{self, Array, Domain, Inline};
use uqa_sql_types::catalog::system::information_schema as info;
pub use work::{CatalogSteps, CatalogValidation, Work as CatalogWork};

pub mod access_methods;
pub mod aggregates;
pub mod collations;
pub mod conversions;
pub mod databases;
pub mod definition_capture;
pub mod expression_text;
pub mod extensions;
pub mod foreign_relations;
pub mod image;
pub mod languages;
mod metadata_relations;
pub mod tablespaces;
pub mod text_search;
pub use metadata_relations::{
    is_histogram_comparable_value, pg_expression_width_with_control, pg_fixed_type_width,
    pg_type_supports_scalar_histogram, pg_typed_value_storage_width,
    pg_typed_value_storage_width_with_control, pg_uses_short_header, pg_value_storage_width,
    pg_value_storage_width_with_control,
};
pub mod backend_activity;
pub mod backend_memory_contexts;
pub mod backend_progress;
pub mod builtin_routines;
pub mod casts;
pub mod lock_status;
pub mod named_definitions;
pub mod namespace_names;
pub mod node_tree;
pub use uqa_sql_types::catalog::oids;
pub mod operators;
pub mod prepared_transactions;
pub mod query_layout;
pub mod record_function;
pub mod regobject;
pub mod resolution;
pub mod result_type;
pub mod server_configuration;
mod server_statistics;
pub mod shared_memory;
pub mod table_definition;
pub mod table_metadata;
pub mod transforms;
pub mod type_definitions;
pub mod type_metadata;
mod type_production;
pub mod type_references;
pub mod wait_events;
pub(crate) use type_production::is_system_catalog_type_oid;
pub use type_production::{system_catalog_domain_with_control, AGEBaseType};

/// Namespace of the `PostgreSQL` system catalogs and bootstrap types.
pub use uqa_sql_types::catalog::PG_CATALOG_SCHEMA;
/// First existing explicit namespace in a fresh database.
pub const PUBLIC_SCHEMA: &str = "public";

pub use uqa_sql_types::catalog::system::AG_CATALOG_SCHEMA;

mod virtual_relations;

/// Bootstrap composite type and array for the information schema catalog name view.
pub const INFORMATION_SCHEMA_CATALOG_ROW_TYPE: i64 = 13_315;
pub const INFORMATION_SCHEMA_CATALOG_ARRAY_TYPE: i64 = 13_314;
pub(crate) use virtual_relations::RecordProjection;
pub use virtual_relations::{
    catalog_descriptors, resolve_virtual_relation, RecordFunctionView, SystemCatalogDescriptor,
    VirtualRelation,
};
mod system_relations;
pub use system_relations::{
    bootstrap::BootstrapRelationTuple, system_relation_oid, SystemRelation,
};

impl VirtualRelation {
    pub fn schema(self) -> Vec<(String, ColumnType)> {
        self.schema_with_control(&uqa_core::memory::ProductionControl::uncontrolled())
            .expect("ordinary catalog schema")
            .into_uncontrolled()
            .expect("ordinary catalog owner")
    }

    pub fn column_names_with_control(
        self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Vec<String>>, crate::SQLError> {
        control.check()?;
        let mut names = uqa_core::memory::ProductionVec::new(*control);
        let mut status = Ok(());
        self.visit_columns(&mut |name, _| {
            if status.is_ok() {
                status = control
                    .copy_text(name)
                    .and_then(|name| names.push_produced(name));
            }
        });
        status?;
        Ok(names.finish()?)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "preserves catalog column and OID order"
    )]
    fn visit_columns(self, visit: &mut dyn FnMut(&'static str, CatalogColumnType)) {
        // Each relation owns its construction frame, keeping unoptimized WASM locals bounded.
        macro_rules! columns {
            ($($name:literal => $ty:expr),* $(,)?) => {{
                fn relation_columns(visit: &mut dyn FnMut(&'static str, CatalogColumnType)) {
                    $(visit($name, $ty);)*
                }
                relation_columns(visit)
            }};
        }

        match self {
            Self::PgForeignDataWrapper
            | Self::PgForeignServer
            | Self::PgForeignTable
            | Self::PgUserMapping
            | Self::PgUserMappings => {
                foreign_relations::visit_columns(self, visit);
            }
            Self::PgAggregate
            | Self::PgAvailableExtensions
            | Self::PgAvailableExtensionVersions
            | Self::PgInitPrivs
            | Self::PgSecLabel
            | Self::PgShSecLabel
            | Self::PgSecLabels
            | Self::PgGroup
            | Self::PgDatabaseRoleSetting
            | Self::PgStatistic
            | Self::PgTimezoneNames
            | Self::PgTimezoneAbbrevs
            | Self::PgStatisticExtData
            | Self::PgStatsExt
            | Self::PgStatsExtExprs
            | Self::PgStats => {
                metadata_relations::visit_columns(self, visit);
            }
            Self::InformationSchemaCatalogName => columns![
                "catalog_name" => Domain(info::SQL_IDENTIFIER.oid),
            ],
            Self::InformationSchemata => columns![
                "catalog_name" => Domain(info::SQL_IDENTIFIER.oid),
                "schema_name" => Domain(info::SQL_IDENTIFIER.oid),
                "schema_owner" => Domain(info::SQL_IDENTIFIER.oid),
                "default_character_set_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "default_character_set_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "default_character_set_name" => Domain(info::SQL_IDENTIFIER.oid),
                "sql_path" => Domain(info::CHARACTER_DATA.oid),
            ],
            Self::InformationTables => columns![
                "table_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "table_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "table_name" => Domain(info::SQL_IDENTIFIER.oid),
                "table_type" => Domain(info::CHARACTER_DATA.oid),
                "self_referencing_column_name" => Domain(info::SQL_IDENTIFIER.oid),
                "reference_generation" => Domain(info::CHARACTER_DATA.oid),
                "user_defined_type_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "user_defined_type_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "user_defined_type_name" => Domain(info::SQL_IDENTIFIER.oid),
                "is_insertable_into" => Domain(info::YES_OR_NO.oid),
                "is_typed" => Domain(info::YES_OR_NO.oid),
                "commit_action" => Domain(info::CHARACTER_DATA.oid),
            ],
            Self::InformationColumns => columns![
                "table_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "table_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "table_name" => Domain(info::SQL_IDENTIFIER.oid),
                "column_name" => Domain(info::SQL_IDENTIFIER.oid),
                "ordinal_position" => Domain(info::CARDINAL_NUMBER.oid),
                "column_default" => Domain(info::CHARACTER_DATA.oid),
                "is_nullable" => Domain(info::YES_OR_NO.oid),
                "data_type" => Domain(info::CHARACTER_DATA.oid),
                "character_maximum_length" => Domain(info::CARDINAL_NUMBER.oid),
                "character_octet_length" => Domain(info::CARDINAL_NUMBER.oid),
                "numeric_precision" => Domain(info::CARDINAL_NUMBER.oid),
                "numeric_precision_radix" => Domain(info::CARDINAL_NUMBER.oid),
                "numeric_scale" => Domain(info::CARDINAL_NUMBER.oid),
                "datetime_precision" => Domain(info::CARDINAL_NUMBER.oid),
                "interval_type" => Domain(info::CHARACTER_DATA.oid),
                "interval_precision" => Domain(info::CARDINAL_NUMBER.oid),
                "character_set_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "character_set_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "character_set_name" => Domain(info::SQL_IDENTIFIER.oid),
                "collation_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "collation_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "collation_name" => Domain(info::SQL_IDENTIFIER.oid),
                "domain_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "domain_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "domain_name" => Domain(info::SQL_IDENTIFIER.oid),
                "udt_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "udt_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "udt_name" => Domain(info::SQL_IDENTIFIER.oid),
                "scope_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "scope_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "scope_name" => Domain(info::SQL_IDENTIFIER.oid),
                "maximum_cardinality" => Domain(info::CARDINAL_NUMBER.oid),
                "dtd_identifier" => Domain(info::SQL_IDENTIFIER.oid),
                "is_self_referencing" => Domain(info::YES_OR_NO.oid),
                "is_identity" => Domain(info::YES_OR_NO.oid),
                "identity_generation" => Domain(info::CHARACTER_DATA.oid),
                "identity_start" => Domain(info::CHARACTER_DATA.oid),
                "identity_increment" => Domain(info::CHARACTER_DATA.oid),
                "identity_maximum" => Domain(info::CHARACTER_DATA.oid),
                "identity_minimum" => Domain(info::CHARACTER_DATA.oid),
                "identity_cycle" => Domain(info::YES_OR_NO.oid),
                "is_generated" => Domain(info::CHARACTER_DATA.oid),
                "generation_expression" => Domain(info::CHARACTER_DATA.oid),
                "is_updatable" => Domain(info::YES_OR_NO.oid),
            ],
            Self::InformationColumnPrivileges | Self::InformationRoleColumnGrants => columns![
                "grantor" => Domain(info::SQL_IDENTIFIER.oid),
                "grantee" => Domain(info::SQL_IDENTIFIER.oid),
                "table_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "table_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "table_name" => Domain(info::SQL_IDENTIFIER.oid),
                "column_name" => Domain(info::SQL_IDENTIFIER.oid),
                "privilege_type" => Domain(info::CHARACTER_DATA.oid),
                "is_grantable" => Domain(info::YES_OR_NO.oid),
            ],
            Self::InformationViews => columns![
                "table_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "table_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "table_name" => Domain(info::SQL_IDENTIFIER.oid),
                "view_definition" => Domain(info::CHARACTER_DATA.oid),
                "check_option" => Domain(info::CHARACTER_DATA.oid),
                "is_updatable" => Domain(info::YES_OR_NO.oid),
                "is_insertable_into" => Domain(info::YES_OR_NO.oid),
                "is_trigger_updatable" => Domain(info::YES_OR_NO.oid),
                "is_trigger_deletable" => Domain(info::YES_OR_NO.oid),
                "is_trigger_insertable_into" => Domain(info::YES_OR_NO.oid),
            ],
            Self::InformationRoutines => information_routines_columns(visit),
            Self::InformationSequences => columns![
                "sequence_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "sequence_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "sequence_name" => Domain(info::SQL_IDENTIFIER.oid),
                "data_type" => Domain(info::CHARACTER_DATA.oid),
                "numeric_precision" => Domain(info::CARDINAL_NUMBER.oid),
                "numeric_precision_radix" => Domain(info::CARDINAL_NUMBER.oid),
                "numeric_scale" => Domain(info::CARDINAL_NUMBER.oid),
                "start_value" => Domain(info::CHARACTER_DATA.oid),
                "minimum_value" => Domain(info::CHARACTER_DATA.oid),
                "maximum_value" => Domain(info::CHARACTER_DATA.oid),
                "increment" => Domain(info::CHARACTER_DATA.oid),
                "cycle_option" => Domain(info::YES_OR_NO.oid),
            ],
            Self::InformationTableConstraints => columns![
                "constraint_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_name" => Domain(info::SQL_IDENTIFIER.oid),
                "table_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "table_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "table_name" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_type" => Domain(info::CHARACTER_DATA.oid),
                "is_deferrable" => Domain(info::YES_OR_NO.oid),
                "initially_deferred" => Domain(info::YES_OR_NO.oid),
                "enforced" => Domain(info::YES_OR_NO.oid),
                "nulls_distinct" => Domain(info::YES_OR_NO.oid),
            ],
            Self::InformationCheckConstraints => columns![
                "constraint_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_name" => Domain(info::SQL_IDENTIFIER.oid),
                "check_clause" => Domain(info::CHARACTER_DATA.oid),
            ],
            Self::InformationDomainConstraints => columns![
                "constraint_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_name" => Domain(info::SQL_IDENTIFIER.oid),
                "domain_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "domain_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "domain_name" => Domain(info::SQL_IDENTIFIER.oid),
                "is_deferrable" => Domain(info::YES_OR_NO.oid),
                "initially_deferred" => Domain(info::YES_OR_NO.oid),
            ],
            Self::InformationKeyColumnUsage => columns![
                "constraint_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_name" => Domain(info::SQL_IDENTIFIER.oid),
                "table_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "table_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "table_name" => Domain(info::SQL_IDENTIFIER.oid),
                "column_name" => Domain(info::SQL_IDENTIFIER.oid),
                "ordinal_position" => Domain(info::CARDINAL_NUMBER.oid),
                "position_in_unique_constraint" => Domain(info::CARDINAL_NUMBER.oid),
            ],
            Self::InformationConstraintColumnUsage => columns![
                "table_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "table_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "table_name" => Domain(info::SQL_IDENTIFIER.oid),
                "column_name" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_name" => Domain(info::SQL_IDENTIFIER.oid),
            ],
            Self::InformationConstraintTableUsage => columns![
                "table_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "table_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "table_name" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_catalog" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_schema" => Domain(info::SQL_IDENTIFIER.oid),
                "constraint_name" => Domain(info::SQL_IDENTIFIER.oid),
            ],
            Self::PgNamespace => columns![
                "oid" => Inline(ColumnType::Oid),
                "nspname" => Inline(ColumnType::Name),
                "nspowner" => Inline(ColumnType::Oid),
                "nspacl" => Array(ColumnType::ACLItem),
            ],
            Self::PgClass => columns![
                "oid" => Inline(ColumnType::Oid),
                "relname" => Inline(ColumnType::Name),
                "relnamespace" => Inline(ColumnType::Oid),
                "reltype" => Inline(ColumnType::Oid),
                "reloftype" => Inline(ColumnType::Oid),
                "relowner" => Inline(ColumnType::Oid),
                "relam" => Inline(ColumnType::Oid),
                "relfilenode" => Inline(ColumnType::Oid),
                "reltablespace" => Inline(ColumnType::Oid),
                "relpages" => Inline(ColumnType::Integer),
                "reltuples" => Inline(ColumnType::Real),
                "relallvisible" => Inline(ColumnType::Integer),
                "relallfrozen" => Inline(ColumnType::Integer),
                "reltoastrelid" => Inline(ColumnType::Oid),
                "relhasindex" => Inline(ColumnType::Boolean),
                "relisshared" => Inline(ColumnType::Boolean),
                "relpersistence" => Inline(ColumnType::InternalChar),
                "relkind" => Inline(ColumnType::InternalChar),
                "relnatts" => Inline(ColumnType::SmallInteger),
                "relchecks" => Inline(ColumnType::SmallInteger),
                "relhasrules" => Inline(ColumnType::Boolean),
                "relhastriggers" => Inline(ColumnType::Boolean),
                "relhassubclass" => Inline(ColumnType::Boolean),
                "relrowsecurity" => Inline(ColumnType::Boolean),
                "relforcerowsecurity" => Inline(ColumnType::Boolean),
                "relispopulated" => Inline(ColumnType::Boolean),
                "relreplident" => Inline(ColumnType::InternalChar),
                "relispartition" => Inline(ColumnType::Boolean),
                "relrewrite" => Inline(ColumnType::Oid),
                "relfrozenxid" => Inline(ColumnType::Xid),
                "relminmxid" => Inline(ColumnType::Xid),
                "relacl" => Array(ColumnType::ACLItem),
                "reloptions" => Array(ColumnType::Text),
                "relpartbound" => Inline(ColumnType::PgNodeTree),
            ],
            Self::PgInherits => columns![
                "inhrelid" => Inline(ColumnType::Oid),
                "inhparent" => Inline(ColumnType::Oid),
                "inhseqno" => Inline(ColumnType::Integer),
                "inhdetachpending" => Inline(ColumnType::Boolean),
            ],
            Self::PgPartitionedTable => columns![
                "partrelid" => Inline(ColumnType::Oid),
                "partstrat" => Inline(ColumnType::InternalChar),
                "partnatts" => Inline(ColumnType::SmallInteger),
                "partdefid" => Inline(ColumnType::Oid),
                "partattrs" => Inline(ColumnType::Int2Vector),
                "partclass" => Inline(ColumnType::OidVector),
                "partcollation" => Inline(ColumnType::OidVector),
                "partexprs" => Inline(ColumnType::PgNodeTree),
            ],
            Self::PgAttribute => columns![
                "attrelid" => Inline(ColumnType::Oid),
                "attname" => Inline(ColumnType::Name),
                "atttypid" => Inline(ColumnType::Oid),
                "attlen" => Inline(ColumnType::SmallInteger),
                "attnum" => Inline(ColumnType::SmallInteger),
                "atttypmod" => Inline(ColumnType::Integer),
                "attndims" => Inline(ColumnType::SmallInteger),
                "attbyval" => Inline(ColumnType::Boolean),
                "attalign" => Inline(ColumnType::InternalChar),
                "attstorage" => Inline(ColumnType::InternalChar),
                "attcompression" => Inline(ColumnType::InternalChar),
                "attnotnull" => Inline(ColumnType::Boolean),
                "atthasdef" => Inline(ColumnType::Boolean),
                "atthasmissing" => Inline(ColumnType::Boolean),
                "attidentity" => Inline(ColumnType::InternalChar),
                "attgenerated" => Inline(ColumnType::InternalChar),
                "attisdropped" => Inline(ColumnType::Boolean),
                "attislocal" => Inline(ColumnType::Boolean),
                "attinhcount" => Inline(ColumnType::SmallInteger),
                "attcollation" => Inline(ColumnType::Oid),
                "attstattarget" => Inline(ColumnType::SmallInteger),
                "attacl" => Array(ColumnType::ACLItem),
                "attoptions" => Array(ColumnType::Text),
                "attfdwoptions" => Array(ColumnType::Text),
                "attmissingval" => Inline(ColumnType::AnyArray),
            ],
            Self::PgAttrdef => columns![
                "oid" => Inline(ColumnType::Oid),
                "adrelid" => Inline(ColumnType::Oid),
                "adnum" => Inline(ColumnType::SmallInteger),
                "adbin" => Inline(ColumnType::PgNodeTree),
            ],
            Self::PgConstraint => columns![
                "oid" => Inline(ColumnType::Oid),
                "conname" => Inline(ColumnType::Name),
                "connamespace" => Inline(ColumnType::Oid),
                "contype" => Inline(ColumnType::InternalChar),
                "condeferrable" => Inline(ColumnType::Boolean),
                "condeferred" => Inline(ColumnType::Boolean),
                "conenforced" => Inline(ColumnType::Boolean),
                "convalidated" => Inline(ColumnType::Boolean),
                "conrelid" => Inline(ColumnType::Oid),
                "contypid" => Inline(ColumnType::Oid),
                "conindid" => Inline(ColumnType::Oid),
                "conparentid" => Inline(ColumnType::Oid),
                "confrelid" => Inline(ColumnType::Oid),
                "confupdtype" => Inline(ColumnType::InternalChar),
                "confdeltype" => Inline(ColumnType::InternalChar),
                "confmatchtype" => Inline(ColumnType::InternalChar),
                "conislocal" => Inline(ColumnType::Boolean),
                "coninhcount" => Inline(ColumnType::SmallInteger),
                "connoinherit" => Inline(ColumnType::Boolean),
                "conperiod" => Inline(ColumnType::Boolean),
                "conkey" => Array(ColumnType::SmallInteger),
                "confkey" => Array(ColumnType::SmallInteger),
                "conpfeqop" => Array(ColumnType::Oid),
                "conppeqop" => Array(ColumnType::Oid),
                "conffeqop" => Array(ColumnType::Oid),
                "confdelsetcols" => Array(ColumnType::SmallInteger),
                "conexclop" => Array(ColumnType::Oid),
                "conbin" => Inline(ColumnType::PgNodeTree),
            ],
            Self::PgIndex => columns![
                "indexrelid" => Inline(ColumnType::Oid),
                "indrelid" => Inline(ColumnType::Oid),
                "indnatts" => Inline(ColumnType::SmallInteger),
                "indnkeyatts" => Inline(ColumnType::SmallInteger),
                "indisunique" => Inline(ColumnType::Boolean),
                "indnullsnotdistinct" => Inline(ColumnType::Boolean),
                "indisprimary" => Inline(ColumnType::Boolean),
                "indisexclusion" => Inline(ColumnType::Boolean),
                "indimmediate" => Inline(ColumnType::Boolean),
                "indisclustered" => Inline(ColumnType::Boolean),
                "indisvalid" => Inline(ColumnType::Boolean),
                "indcheckxmin" => Inline(ColumnType::Boolean),
                "indisready" => Inline(ColumnType::Boolean),
                "indislive" => Inline(ColumnType::Boolean),
                "indisreplident" => Inline(ColumnType::Boolean),
                "indkey" => Inline(ColumnType::Int2Vector),
                "indcollation" => Inline(ColumnType::OidVector),
                "indclass" => Inline(ColumnType::OidVector),
                "indoption" => Inline(ColumnType::Int2Vector),
                "indexprs" => Inline(ColumnType::PgNodeTree),
                "indpred" => Inline(ColumnType::PgNodeTree),
            ],
            Self::PgTrigger => columns![
                "oid" => Inline(ColumnType::Oid),
                "tgrelid" => Inline(ColumnType::Oid),
                "tgparentid" => Inline(ColumnType::Oid),
                "tgname" => Inline(ColumnType::Name),
                "tgfoid" => Inline(ColumnType::Oid),
                "tgtype" => Inline(ColumnType::SmallInteger),
                "tgenabled" => Inline(ColumnType::InternalChar),
                "tgisinternal" => Inline(ColumnType::Boolean),
                "tgconstrrelid" => Inline(ColumnType::Oid),
                "tgconstrindid" => Inline(ColumnType::Oid),
                "tgconstraint" => Inline(ColumnType::Oid),
                "tgdeferrable" => Inline(ColumnType::Boolean),
                "tginitdeferred" => Inline(ColumnType::Boolean),
                "tgnargs" => Inline(ColumnType::SmallInteger),
                "tgattr" => Inline(ColumnType::Int2Vector),
                "tgargs" => Inline(ColumnType::Bytea),
                "tgqual" => Inline(ColumnType::PgNodeTree),
                "tgoldtable" => Inline(ColumnType::Name),
                "tgnewtable" => Inline(ColumnType::Name),
            ],
            Self::PgEventTrigger => columns![
                "oid" => Inline(ColumnType::Oid),
                "evtname" => Inline(ColumnType::Name),
                "evtevent" => Inline(ColumnType::Name),
                "evtowner" => Inline(ColumnType::Oid),
                "evtfoid" => Inline(ColumnType::Oid),
                "evtenabled" => Inline(ColumnType::InternalChar),
                "evttags" => Array(ColumnType::Text),
            ],
            Self::PgRewrite => columns![
                "oid" => Inline(ColumnType::Oid),
                "rulename" => Inline(ColumnType::Name),
                "ev_class" => Inline(ColumnType::Oid),
                "ev_type" => Inline(ColumnType::InternalChar),
                "ev_enabled" => Inline(ColumnType::InternalChar),
                "is_instead" => Inline(ColumnType::Boolean),
                "ev_qual" => Inline(ColumnType::PgNodeTree),
                "ev_action" => Inline(ColumnType::PgNodeTree),
            ],
            Self::PgRules => columns![
                "schemaname" => Inline(ColumnType::Name),
                "tablename" => Inline(ColumnType::Name),
                "rulename" => Inline(ColumnType::Name),
                "definition" => Inline(ColumnType::Text),
            ],
            Self::PgTables => columns![
                "schemaname" => Inline(ColumnType::Name),
                "tablename" => Inline(ColumnType::Name),
                "tableowner" => Inline(ColumnType::Name),
                "tablespace" => Inline(ColumnType::Name),
                "hasindexes" => Inline(ColumnType::Boolean),
                "hasrules" => Inline(ColumnType::Boolean),
                "hastriggers" => Inline(ColumnType::Boolean),
                "rowsecurity" => Inline(ColumnType::Boolean),
            ],
            Self::PgViews => columns![
                "schemaname" => Inline(ColumnType::Name),
                "viewname" => Inline(ColumnType::Name),
                "viewowner" => Inline(ColumnType::Name),
                "definition" => Inline(ColumnType::Text),
            ],
            Self::PgIndexes => columns![
                "schemaname" => Inline(ColumnType::Name),
                "tablename" => Inline(ColumnType::Name),
                "indexname" => Inline(ColumnType::Name),
                "tablespace" => Inline(ColumnType::Name),
                "indexdef" => Inline(ColumnType::Text),
            ],
            Self::PgType => columns![
                "oid" => Inline(ColumnType::Oid),
                "typname" => Inline(ColumnType::Name),
                "typnamespace" => Inline(ColumnType::Oid),
                "typowner" => Inline(ColumnType::Oid),
                "typlen" => Inline(ColumnType::SmallInteger),
                "typbyval" => Inline(ColumnType::Boolean),
                "typtype" => Inline(ColumnType::InternalChar),
                "typcategory" => Inline(ColumnType::InternalChar),
                "typispreferred" => Inline(ColumnType::Boolean),
                "typisdefined" => Inline(ColumnType::Boolean),
                "typdelim" => Inline(ColumnType::InternalChar),
                "typrelid" => Inline(ColumnType::Oid),
                "typsubscript" => Inline(ColumnType::Regproc),
                "typelem" => Inline(ColumnType::Oid),
                "typarray" => Inline(ColumnType::Oid),
                "typinput" => Inline(ColumnType::Regproc),
                "typoutput" => Inline(ColumnType::Regproc),
                "typreceive" => Inline(ColumnType::Regproc),
                "typsend" => Inline(ColumnType::Regproc),
                "typmodin" => Inline(ColumnType::Regproc),
                "typmodout" => Inline(ColumnType::Regproc),
                "typanalyze" => Inline(ColumnType::Regproc),
                "typalign" => Inline(ColumnType::InternalChar),
                "typstorage" => Inline(ColumnType::InternalChar),
                "typnotnull" => Inline(ColumnType::Boolean),
                "typbasetype" => Inline(ColumnType::Oid),
                "typtypmod" => Inline(ColumnType::Integer),
                "typndims" => Inline(ColumnType::Integer),
                "typcollation" => Inline(ColumnType::Oid),
                "typdefaultbin" => Inline(ColumnType::PgNodeTree),
                "typdefault" => Inline(ColumnType::Text),
                "typacl" => Array(ColumnType::ACLItem),
            ],
            Self::PgEnum => columns![
                "oid" => Inline(ColumnType::Oid),
                "enumtypid" => Inline(ColumnType::Oid),
                "enumsortorder" => Inline(ColumnType::Real),
                "enumlabel" => Inline(ColumnType::Name),
            ],
            Self::PgCast => columns![
                "oid" => Inline(ColumnType::Oid),
                "castsource" => Inline(ColumnType::Oid),
                "casttarget" => Inline(ColumnType::Oid),
                "castfunc" => Inline(ColumnType::Oid),
                "castcontext" => Inline(ColumnType::InternalChar),
                "castmethod" => Inline(ColumnType::InternalChar),
            ],
            Self::PgTsConfig => columns![
                "oid" => Inline(ColumnType::Oid),
                "cfgname" => Inline(ColumnType::Name),
                "cfgnamespace" => Inline(ColumnType::Oid),
                "cfgowner" => Inline(ColumnType::Oid),
                "cfgparser" => Inline(ColumnType::Oid),
            ],
            Self::PgTsConfigMap => columns![
                "mapcfg" => Inline(ColumnType::Oid),
                "maptokentype" => Inline(ColumnType::Integer),
                "mapseqno" => Inline(ColumnType::Integer),
                "mapdict" => Inline(ColumnType::Oid),
            ],
            Self::PgTsDict => columns![
                "oid" => Inline(ColumnType::Oid),
                "dictname" => Inline(ColumnType::Name),
                "dictnamespace" => Inline(ColumnType::Oid),
                "dictowner" => Inline(ColumnType::Oid),
                "dicttemplate" => Inline(ColumnType::Oid),
                "dictinitoption" => Inline(ColumnType::Text),
            ],
            Self::PgTsParser => columns![
                "oid" => Inline(ColumnType::Oid),
                "prsname" => Inline(ColumnType::Name),
                "prsnamespace" => Inline(ColumnType::Oid),
                "prsstart" => Inline(ColumnType::Regproc),
                "prstoken" => Inline(ColumnType::Regproc),
                "prsend" => Inline(ColumnType::Regproc),
                "prsheadline" => Inline(ColumnType::Regproc),
                "prslextype" => Inline(ColumnType::Regproc),
            ],
            Self::PgTsTemplate => columns![
                "oid" => Inline(ColumnType::Oid),
                "tmplname" => Inline(ColumnType::Name),
                "tmplnamespace" => Inline(ColumnType::Oid),
                "tmplinit" => Inline(ColumnType::Regproc),
                "tmpllexize" => Inline(ColumnType::Regproc),
            ],
            Self::PgConversion => columns![
                "oid" => Inline(ColumnType::Oid),
                "conname" => Inline(ColumnType::Name),
                "connamespace" => Inline(ColumnType::Oid),
                "conowner" => Inline(ColumnType::Oid),
                "conforencoding" => Inline(ColumnType::Integer),
                "contoencoding" => Inline(ColumnType::Integer),
                "conproc" => Inline(ColumnType::Regproc),
                "condefault" => Inline(ColumnType::Boolean),
            ],
            Self::PgTransform => columns![
                "oid" => Inline(ColumnType::Oid),
                "trftype" => Inline(ColumnType::Oid),
                "trflang" => Inline(ColumnType::Oid),
                "trffromsql" => Inline(ColumnType::Regproc),
                "trftosql" => Inline(ColumnType::Regproc),
            ],
            Self::PgOperator => columns![
                "oid" => Inline(ColumnType::Oid),
                "oprname" => Inline(ColumnType::Name),
                "oprnamespace" => Inline(ColumnType::Oid),
                "oprowner" => Inline(ColumnType::Oid),
                "oprkind" => Inline(ColumnType::InternalChar),
                "oprcanmerge" => Inline(ColumnType::Boolean),
                "oprcanhash" => Inline(ColumnType::Boolean),
                "oprleft" => Inline(ColumnType::Oid),
                "oprright" => Inline(ColumnType::Oid),
                "oprresult" => Inline(ColumnType::Oid),
                "oprcom" => Inline(ColumnType::Oid),
                "oprnegate" => Inline(ColumnType::Oid),
                "oprcode" => Inline(ColumnType::Regproc),
                "oprrest" => Inline(ColumnType::Regproc),
                "oprjoin" => Inline(ColumnType::Regproc),
            ],
            Self::PgAmop => columns![
                "oid" => Inline(ColumnType::Oid),
                "amopfamily" => Inline(ColumnType::Oid),
                "amoplefttype" => Inline(ColumnType::Oid),
                "amoprighttype" => Inline(ColumnType::Oid),
                "amopstrategy" => Inline(ColumnType::SmallInteger),
                "amoppurpose" => Inline(ColumnType::InternalChar),
                "amopopr" => Inline(ColumnType::Oid),
                "amopmethod" => Inline(ColumnType::Oid),
                "amopsortfamily" => Inline(ColumnType::Oid),
            ],
            Self::PgAmproc => columns![
                "oid" => Inline(ColumnType::Oid),
                "amprocfamily" => Inline(ColumnType::Oid),
                "amproclefttype" => Inline(ColumnType::Oid),
                "amprocrighttype" => Inline(ColumnType::Oid),
                "amprocnum" => Inline(ColumnType::SmallInteger),
                "amproc" => Inline(ColumnType::Regproc),
            ],
            Self::PgOpclass => columns![
                "oid" => Inline(ColumnType::Oid),
                "opcmethod" => Inline(ColumnType::Oid),
                "opcname" => Inline(ColumnType::Name),
                "opcnamespace" => Inline(ColumnType::Oid),
                "opcowner" => Inline(ColumnType::Oid),
                "opcfamily" => Inline(ColumnType::Oid),
                "opcintype" => Inline(ColumnType::Oid),
                "opcdefault" => Inline(ColumnType::Boolean),
                "opckeytype" => Inline(ColumnType::Oid),
            ],
            Self::PgOpfamily => columns![
                "oid" => Inline(ColumnType::Oid),
                "opfmethod" => Inline(ColumnType::Oid),
                "opfname" => Inline(ColumnType::Name),
                "opfnamespace" => Inline(ColumnType::Oid),
                "opfowner" => Inline(ColumnType::Oid),
            ],
            Self::PgAm => columns![
                "oid" => Inline(ColumnType::Oid),
                "amname" => Inline(ColumnType::Name),
                "amhandler" => Inline(ColumnType::Regproc),
                "amtype" => Inline(ColumnType::InternalChar),
            ],
            Self::PgRange => columns![
                "rngtypid" => Inline(ColumnType::Oid),
                "rngsubtype" => Inline(ColumnType::Oid),
                "rngmultitypid" => Inline(ColumnType::Oid),
                "rngcollation" => Inline(ColumnType::Oid),
                "rngsubopc" => Inline(ColumnType::Oid),
                "rngcanonical" => Inline(ColumnType::Regproc),
                "rngsubdiff" => Inline(ColumnType::Regproc),
            ],
            Self::PgProc => columns![
                "oid" => Inline(ColumnType::Oid),
                "proname" => Inline(ColumnType::Name),
                "pronamespace" => Inline(ColumnType::Oid),
                "proowner" => Inline(ColumnType::Oid),
                "prolang" => Inline(ColumnType::Oid),
                "procost" => Inline(ColumnType::Real),
                "prorows" => Inline(ColumnType::Real),
                "provariadic" => Inline(ColumnType::Oid),
                "prosupport" => Inline(ColumnType::Regproc),
                "prokind" => Inline(ColumnType::InternalChar),
                "prosecdef" => Inline(ColumnType::Boolean),
                "proleakproof" => Inline(ColumnType::Boolean),
                "proisstrict" => Inline(ColumnType::Boolean),
                "proretset" => Inline(ColumnType::Boolean),
                "provolatile" => Inline(ColumnType::InternalChar),
                "proparallel" => Inline(ColumnType::InternalChar),
                "pronargs" => Inline(ColumnType::SmallInteger),
                "pronargdefaults" => Inline(ColumnType::SmallInteger),
                "prorettype" => Inline(ColumnType::Oid),
                "proargtypes" => Inline(ColumnType::OidVector),
                "proallargtypes" => Array(ColumnType::Oid),
                "proargmodes" => Array(ColumnType::InternalChar),
                "proargnames" => Array(ColumnType::Text),
                "proargdefaults" => Inline(ColumnType::PgNodeTree),
                "protrftypes" => Array(ColumnType::Oid),
                "prosrc" => Inline(ColumnType::Text),
                "probin" => Inline(ColumnType::Text),
                "prosqlbody" => Inline(ColumnType::PgNodeTree),
                "proconfig" => Array(ColumnType::Text),
                "proacl" => Array(ColumnType::ACLItem),
            ],
            Self::PgLanguage => columns![
                "oid" => Inline(ColumnType::Oid),
                "lanname" => Inline(ColumnType::Name),
                "lanowner" => Inline(ColumnType::Oid),
                "lanispl" => Inline(ColumnType::Boolean),
                "lanpltrusted" => Inline(ColumnType::Boolean),
                "lanplcallfoid" => Inline(ColumnType::Oid),
                "laninline" => Inline(ColumnType::Oid),
                "lanvalidator" => Inline(ColumnType::Oid),
                "lanacl" => Array(ColumnType::ACLItem),
            ],
            Self::PgExtension => columns![
                "oid" => Inline(ColumnType::Oid),
                "extname" => Inline(ColumnType::Name),
                "extowner" => Inline(ColumnType::Oid),
                "extnamespace" => Inline(ColumnType::Oid),
                "extrelocatable" => Inline(ColumnType::Boolean),
                "extversion" => Inline(ColumnType::Text),
                "extconfig" => Array(ColumnType::Oid),
                "extcondition" => Array(ColumnType::Text),
            ],
            Self::PgTablespace => columns![
                "oid" => Inline(ColumnType::Oid),
                "spcname" => Inline(ColumnType::Name),
                "spcowner" => Inline(ColumnType::Oid),
                "spcacl" => Array(ColumnType::ACLItem),
                "spcoptions" => Array(ColumnType::Text),
            ],
            Self::PgDatabase => columns![
                "oid" => Inline(ColumnType::Oid),
                "datname" => Inline(ColumnType::Name),
                "datdba" => Inline(ColumnType::Oid),
                "encoding" => Inline(ColumnType::Integer),
                "datlocprovider" => Inline(ColumnType::InternalChar),
                "datistemplate" => Inline(ColumnType::Boolean),
                "datallowconn" => Inline(ColumnType::Boolean),
                "dathasloginevt" => Inline(ColumnType::Boolean),
                "datconnlimit" => Inline(ColumnType::Integer),
                "datfrozenxid" => Inline(ColumnType::Xid),
                "datminmxid" => Inline(ColumnType::Xid),
                "dattablespace" => Inline(ColumnType::Oid),
                "datcollate" => Inline(ColumnType::Text),
                "datctype" => Inline(ColumnType::Text),
                "datlocale" => Inline(ColumnType::Text),
                "daticurules" => Inline(ColumnType::Text),
                "datcollversion" => Inline(ColumnType::Text),
                "datacl" => Array(ColumnType::ACLItem),
            ],
            Self::PgAuthid => columns![
                "oid" => Inline(ColumnType::Oid),
                "rolname" => Inline(ColumnType::Name),
                "rolsuper" => Inline(ColumnType::Boolean),
                "rolinherit" => Inline(ColumnType::Boolean),
                "rolcreaterole" => Inline(ColumnType::Boolean),
                "rolcreatedb" => Inline(ColumnType::Boolean),
                "rolcanlogin" => Inline(ColumnType::Boolean),
                "rolreplication" => Inline(ColumnType::Boolean),
                "rolbypassrls" => Inline(ColumnType::Boolean),
                "rolconnlimit" => Inline(ColumnType::Integer),
                "rolpassword" => Inline(ColumnType::Text),
                "rolvaliduntil" => Inline(ColumnType::TimestampTz),
            ],
            Self::PgLargeObject => columns![
                "loid" => Inline(ColumnType::Oid),
                "pageno" => Inline(ColumnType::Integer),
                "data" => Inline(ColumnType::Bytea),
            ],
            Self::PgLargeObjectMetadata => columns![
                "oid" => Inline(ColumnType::Oid),
                "lomowner" => Inline(ColumnType::Oid),
                "lomacl" => Array(ColumnType::ACLItem),
            ],
            Self::PgParameterACL => columns![
                "oid" => Inline(ColumnType::Oid),
                "parname" => Inline(ColumnType::Text),
                "paracl" => Array(ColumnType::ACLItem),
            ],
            Self::PgDefaultACL => columns![
                "oid" => Inline(ColumnType::Oid),
                "defaclrole" => Inline(ColumnType::Oid),
                "defaclnamespace" => Inline(ColumnType::Oid),
                "defaclobjtype" => Inline(ColumnType::InternalChar),
                "defaclacl" => Array(ColumnType::ACLItem),
            ],
            Self::PgAuthMembers => columns![
                "oid" => Inline(ColumnType::Oid),
                "roleid" => Inline(ColumnType::Oid),
                "member" => Inline(ColumnType::Oid),
                "grantor" => Inline(ColumnType::Oid),
                "admin_option" => Inline(ColumnType::Boolean),
                "inherit_option" => Inline(ColumnType::Boolean),
                "set_option" => Inline(ColumnType::Boolean),
            ],
            Self::PgRoles => columns![
                "rolname" => Inline(ColumnType::Name),
                "rolsuper" => Inline(ColumnType::Boolean),
                "rolinherit" => Inline(ColumnType::Boolean),
                "rolcreaterole" => Inline(ColumnType::Boolean),
                "rolcreatedb" => Inline(ColumnType::Boolean),
                "rolcanlogin" => Inline(ColumnType::Boolean),
                "rolreplication" => Inline(ColumnType::Boolean),
                "rolconnlimit" => Inline(ColumnType::Integer),
                "rolpassword" => Inline(ColumnType::Text),
                "rolvaliduntil" => Inline(ColumnType::TimestampTz),
                "rolbypassrls" => Inline(ColumnType::Boolean),
                "rolconfig" => Array(ColumnType::Text),
                "oid" => Inline(ColumnType::Oid),
            ],
            Self::PgUser | Self::PgShadow => columns![
                "usename" => Inline(ColumnType::Name),
                "usesysid" => Inline(ColumnType::Oid),
                "usecreatedb" => Inline(ColumnType::Boolean),
                "usesuper" => Inline(ColumnType::Boolean),
                "userepl" => Inline(ColumnType::Boolean),
                "usebypassrls" => Inline(ColumnType::Boolean),
                "passwd" => Inline(ColumnType::Text),
                "valuntil" => Inline(ColumnType::TimestampTz),
                "useconfig" => Array(ColumnType::Text),
            ],
            Self::PgLocks
            | Self::PgShmemAllocations
            | Self::PgShmemAllocationsNUMA
            | Self::PgAIOs
            | Self::PgStatSLRU
            | Self::PgStatRecoveryPrefetch
            | Self::PgStatArchiver
            | Self::PgStatIO
            | Self::PgStatWAL
            | Self::PgConfig
            | Self::PgFileSettings
            | Self::PgHBAFileRules
            | Self::PgIdentFileMappings
            | Self::PgBackendMemoryContexts
            | Self::PgReplicationOriginStatus
            | Self::PgWaitEvents => {
                // Visit the signature without materializing its types. Schema production owns any nested allocations.
                let view = self.record_function_view().expect("record projection");
                let record = record_function::CatalogRecord::by_oid(i64::from(view.routine.oid))
                    .expect("declared record function");
                let outputs = &record.all_types()[view.routine.argument_types.len()..];
                for (&name, &oid) in view.columns.iter().zip(outputs) {
                    visit(name, CatalogColumnType::Builtin(oid));
                }
            }
            Self::PgStatActivity | Self::PgStatSSL | Self::PgStatGSSAPI => {
                for &column in self.activity_view().expect("activity relation").columns() {
                    visit(column.name(), Inline(column.ty().clone()));
                }
            }
            Self::PgStatProgressCopy
            | Self::PgStatProgressAnalyze
            | Self::PgStatProgressCluster
            | Self::PgStatProgressVacuum
            | Self::PgStatProgressCreateIndex
            | Self::PgStatProgressBaseBackup => {
                for &column in self.progress_view().expect("progress relation").columns {
                    visit(column.name(), Inline(column.ty()));
                }
            }
            Self::PgStatAllTables | Self::PgStatSysTables | Self::PgStatUserTables => columns![
                "relid" => Inline(ColumnType::Oid),
                "schemaname" => Inline(ColumnType::Name),
                "relname" => Inline(ColumnType::Name),
                "seq_scan" => Inline(ColumnType::BigInteger),
                "last_seq_scan" => Inline(ColumnType::TimestampTz),
                "seq_tup_read" => Inline(ColumnType::BigInteger),
                "idx_scan" => Inline(ColumnType::BigInteger),
                "last_idx_scan" => Inline(ColumnType::TimestampTz),
                "idx_tup_fetch" => Inline(ColumnType::BigInteger),
                "n_tup_ins" => Inline(ColumnType::BigInteger),
                "n_tup_upd" => Inline(ColumnType::BigInteger),
                "n_tup_del" => Inline(ColumnType::BigInteger),
                "n_tup_hot_upd" => Inline(ColumnType::BigInteger),
                "n_tup_newpage_upd" => Inline(ColumnType::BigInteger),
                "n_live_tup" => Inline(ColumnType::BigInteger),
                "n_dead_tup" => Inline(ColumnType::BigInteger),
                "n_mod_since_analyze" => Inline(ColumnType::BigInteger),
                "n_ins_since_vacuum" => Inline(ColumnType::BigInteger),
                "last_vacuum" => Inline(ColumnType::TimestampTz),
                "last_autovacuum" => Inline(ColumnType::TimestampTz),
                "last_analyze" => Inline(ColumnType::TimestampTz),
                "last_autoanalyze" => Inline(ColumnType::TimestampTz),
                "vacuum_count" => Inline(ColumnType::BigInteger),
                "autovacuum_count" => Inline(ColumnType::BigInteger),
                "analyze_count" => Inline(ColumnType::BigInteger),
                "autoanalyze_count" => Inline(ColumnType::BigInteger),
                "total_vacuum_time" => Inline(ColumnType::DoublePrecision),
                "total_autovacuum_time" => Inline(ColumnType::DoublePrecision),
                "total_analyze_time" => Inline(ColumnType::DoublePrecision),
                "total_autoanalyze_time" => Inline(ColumnType::DoublePrecision),
            ],
            Self::PgStatXactAllTables | Self::PgStatXactSysTables | Self::PgStatXactUserTables => {
                columns![
                    "relid" => Inline(ColumnType::Oid),
                    "schemaname" => Inline(ColumnType::Name),
                    "relname" => Inline(ColumnType::Name),
                    "seq_scan" => Inline(ColumnType::BigInteger),
                    "seq_tup_read" => Inline(ColumnType::BigInteger),
                    "idx_scan" => Inline(ColumnType::BigInteger),
                    "idx_tup_fetch" => Inline(ColumnType::BigInteger),
                    "n_tup_ins" => Inline(ColumnType::BigInteger),
                    "n_tup_upd" => Inline(ColumnType::BigInteger),
                    "n_tup_del" => Inline(ColumnType::BigInteger),
                    "n_tup_hot_upd" => Inline(ColumnType::BigInteger),
                    "n_tup_newpage_upd" => Inline(ColumnType::BigInteger),
                ];
            }
            Self::PgStatAllIndexes | Self::PgStatSysIndexes | Self::PgStatUserIndexes => columns![
                "relid" => Inline(ColumnType::Oid),
                "indexrelid" => Inline(ColumnType::Oid),
                "schemaname" => Inline(ColumnType::Name),
                "relname" => Inline(ColumnType::Name),
                "indexrelname" => Inline(ColumnType::Name),
                "idx_scan" => Inline(ColumnType::BigInteger),
                "last_idx_scan" => Inline(ColumnType::TimestampTz),
                "idx_tup_read" => Inline(ColumnType::BigInteger),
                "idx_tup_fetch" => Inline(ColumnType::BigInteger),
            ],
            Self::PgStatIOAllTables | Self::PgStatIOSysTables | Self::PgStatIOUserTables => {
                columns![
                    "relid" => Inline(ColumnType::Oid),
                    "schemaname" => Inline(ColumnType::Name),
                    "relname" => Inline(ColumnType::Name),
                    "heap_blks_read" => Inline(ColumnType::BigInteger),
                    "heap_blks_hit" => Inline(ColumnType::BigInteger),
                    "idx_blks_read" => Inline(ColumnType::BigInteger),
                    "idx_blks_hit" => Inline(ColumnType::BigInteger),
                    "toast_blks_read" => Inline(ColumnType::BigInteger),
                    "toast_blks_hit" => Inline(ColumnType::BigInteger),
                    "tidx_blks_read" => Inline(ColumnType::BigInteger),
                    "tidx_blks_hit" => Inline(ColumnType::BigInteger),
                ];
            }
            Self::PgStatIOAllIndexes | Self::PgStatIOSysIndexes | Self::PgStatIOUserIndexes => {
                columns![
                    "relid" => Inline(ColumnType::Oid),
                    "indexrelid" => Inline(ColumnType::Oid),
                    "schemaname" => Inline(ColumnType::Name),
                    "relname" => Inline(ColumnType::Name),
                    "indexrelname" => Inline(ColumnType::Name),
                    "idx_blks_read" => Inline(ColumnType::BigInteger),
                    "idx_blks_hit" => Inline(ColumnType::BigInteger),
                ];
            }
            Self::PgStatIOAllSequences
            | Self::PgStatIOSysSequences
            | Self::PgStatIOUserSequences => columns![
                "relid" => Inline(ColumnType::Oid),
                "schemaname" => Inline(ColumnType::Name),
                "relname" => Inline(ColumnType::Name),
                "blks_read" => Inline(ColumnType::BigInteger),
                "blks_hit" => Inline(ColumnType::BigInteger),
            ],
            Self::PgStatBackgroundWriter | Self::PgStatCheckpointer => {
                for &(name, operation) in self.server_counters() {
                    visit(
                        name,
                        CatalogColumnType::Builtin(operation.entry().return_type),
                    );
                }
            }
            Self::PgStatDatabase => columns![
                "datid" => Inline(ColumnType::Oid),
                "datname" => Inline(ColumnType::Name),
                "numbackends" => Inline(ColumnType::Integer),
                "xact_commit" => Inline(ColumnType::BigInteger),
                "xact_rollback" => Inline(ColumnType::BigInteger),
                "blks_read" => Inline(ColumnType::BigInteger),
                "blks_hit" => Inline(ColumnType::BigInteger),
                "tup_returned" => Inline(ColumnType::BigInteger),
                "tup_fetched" => Inline(ColumnType::BigInteger),
                "tup_inserted" => Inline(ColumnType::BigInteger),
                "tup_updated" => Inline(ColumnType::BigInteger),
                "tup_deleted" => Inline(ColumnType::BigInteger),
                "conflicts" => Inline(ColumnType::BigInteger),
                "temp_files" => Inline(ColumnType::BigInteger),
                "temp_bytes" => Inline(ColumnType::BigInteger),
                "deadlocks" => Inline(ColumnType::BigInteger),
                "checksum_failures" => Inline(ColumnType::BigInteger),
                "checksum_last_failure" => Inline(ColumnType::TimestampTz),
                "blk_read_time" => Inline(ColumnType::DoublePrecision),
                "blk_write_time" => Inline(ColumnType::DoublePrecision),
                "session_time" => Inline(ColumnType::DoublePrecision),
                "active_time" => Inline(ColumnType::DoublePrecision),
                "idle_in_transaction_time" => Inline(ColumnType::DoublePrecision),
                "sessions" => Inline(ColumnType::BigInteger),
                "sessions_abandoned" => Inline(ColumnType::BigInteger),
                "sessions_fatal" => Inline(ColumnType::BigInteger),
                "sessions_killed" => Inline(ColumnType::BigInteger),
                "parallel_workers_to_launch" => Inline(ColumnType::BigInteger),
                "parallel_workers_launched" => Inline(ColumnType::BigInteger),
                "stats_reset" => Inline(ColumnType::TimestampTz),
            ],
            Self::PgStatDatabaseConflicts => columns![
                "datid" => Inline(ColumnType::Oid),
                "datname" => Inline(ColumnType::Name),
                "confl_tablespace" => Inline(ColumnType::BigInteger),
                "confl_lock" => Inline(ColumnType::BigInteger),
                "confl_snapshot" => Inline(ColumnType::BigInteger),
                "confl_bufferpin" => Inline(ColumnType::BigInteger),
                "confl_deadlock" => Inline(ColumnType::BigInteger),
                "confl_active_logicalslot" => Inline(ColumnType::BigInteger),
            ],
            Self::PgStatUserFunctions | Self::PgStatXactUserFunctions => columns![
                "funcid" => Inline(ColumnType::Oid),
                "schemaname" => Inline(ColumnType::Name),
                "funcname" => Inline(ColumnType::Name),
                "calls" => Inline(ColumnType::BigInteger),
                "total_time" => Inline(ColumnType::DoublePrecision),
                "self_time" => Inline(ColumnType::DoublePrecision),
            ],
            Self::PgCursors => columns![
                "name" => Inline(ColumnType::Text),
                "statement" => Inline(ColumnType::Text),
                "is_holdable" => Inline(ColumnType::Boolean),
                "is_binary" => Inline(ColumnType::Boolean),
                "is_scrollable" => Inline(ColumnType::Boolean),
                "creation_time" => Inline(ColumnType::TimestampTz),
            ],
            Self::PgPreparedTransactions => {
                for &field in prepared_transactions::Field::OUTPUT {
                    let (name, ty) = field.view_column();
                    visit(name, Inline(ty));
                }
            }
            Self::PgPreparedStatements => columns![
                "name" => Inline(ColumnType::Text),
                "statement" => Inline(ColumnType::Text),
                "prepare_time" => Inline(ColumnType::TimestampTz),
                "parameter_types" => Array(ColumnType::Regtype),
                "result_types" => Array(ColumnType::Regtype),
                "from_sql" => Inline(ColumnType::Boolean),
                "generic_plans" => Inline(ColumnType::BigInteger),
                "custom_plans" => Inline(ColumnType::BigInteger),
            ],
            Self::PgSettings => columns![
                "name" => Inline(ColumnType::Text),
                "setting" => Inline(ColumnType::Text),
                "unit" => Inline(ColumnType::Text),
                "category" => Inline(ColumnType::Text),
                "short_desc" => Inline(ColumnType::Text),
                "extra_desc" => Inline(ColumnType::Text),
                "context" => Inline(ColumnType::Text),
                "vartype" => Inline(ColumnType::Text),
                "source" => Inline(ColumnType::Text),
                "min_val" => Inline(ColumnType::Text),
                "max_val" => Inline(ColumnType::Text),
                "enumvals" => Array(ColumnType::Text),
                "boot_val" => Inline(ColumnType::Text),
                "reset_val" => Inline(ColumnType::Text),
                "sourcefile" => Inline(ColumnType::Text),
                "sourceline" => Inline(ColumnType::Integer),
                "pending_restart" => Inline(ColumnType::Boolean),
            ],
            Self::PgDescription => columns![
                "objoid" => Inline(ColumnType::Oid),
                "classoid" => Inline(ColumnType::Oid),
                "objsubid" => Inline(ColumnType::Integer),
                "description" => Inline(ColumnType::Text),
            ],
            Self::PgShDescription => columns![
                "objoid" => Inline(ColumnType::Oid),
                "classoid" => Inline(ColumnType::Oid),
                "description" => Inline(ColumnType::Text),
            ],
            Self::PgDepend => columns![
                "classid" => Inline(ColumnType::Oid),
                "objid" => Inline(ColumnType::Oid),
                "objsubid" => Inline(ColumnType::Integer),
                "refclassid" => Inline(ColumnType::Oid),
                "refobjid" => Inline(ColumnType::Oid),
                "refobjsubid" => Inline(ColumnType::Integer),
                "deptype" => Inline(ColumnType::InternalChar),
            ],
            Self::PgShdepend => columns![
                "dbid" => Inline(ColumnType::Oid),
                "classid" => Inline(ColumnType::Oid),
                "objid" => Inline(ColumnType::Oid),
                "objsubid" => Inline(ColumnType::Integer),
                "refclassid" => Inline(ColumnType::Oid),
                "refobjid" => Inline(ColumnType::Oid),
                "deptype" => Inline(ColumnType::InternalChar),
            ],
            Self::PgMatviews => columns![
                "schemaname" => Inline(ColumnType::Name),
                "matviewname" => Inline(ColumnType::Name),
                "matviewowner" => Inline(ColumnType::Name),
                "tablespace" => Inline(ColumnType::Name),
                "hasindexes" => Inline(ColumnType::Boolean),
                "ispopulated" => Inline(ColumnType::Boolean),
                "definition" => Inline(ColumnType::Text),
            ],
            Self::PgPolicy => columns![
                "oid" => Inline(ColumnType::Oid),
                "polname" => Inline(ColumnType::Name),
                "polrelid" => Inline(ColumnType::Oid),
                "polcmd" => Inline(ColumnType::InternalChar),
                "polpermissive" => Inline(ColumnType::Boolean),
                "polroles" => Array(ColumnType::Oid),
                "polqual" => Inline(ColumnType::PgNodeTree),
                "polwithcheck" => Inline(ColumnType::PgNodeTree),
            ],
            Self::PgPolicies => columns![
                "schemaname" => Inline(ColumnType::Name),
                "tablename" => Inline(ColumnType::Name),
                "policyname" => Inline(ColumnType::Name),
                "permissive" => Inline(ColumnType::Text),
                "roles" => Array(ColumnType::Name),
                "cmd" => Inline(ColumnType::Text),
                "qual" => Inline(ColumnType::Text),
                "with_check" => Inline(ColumnType::Text),
            ],
            Self::PgSubscription => {
                for attr in subscriptions::SubscriptionAttribute::ALL {
                    visit(attr.name(), attr.column_type());
                }
            }
            Self::PgStatReplication => {
                use wal_activity::{SenderField, SENDER_ACTIVITY};
                for &field in SenderField::OUTPUT {
                    visit(field.name(), Inline(field.column_type()));
                    if field == SenderField::PID {
                        for &column in SENDER_ACTIVITY {
                            visit(column.name(), Inline(column.ty().clone()));
                        }
                    }
                }
            }
            Self::PgStatWALReceiver => {
                for &field in wal_activity::ReceiverField::OUTPUT {
                    visit(field.name(), Inline(field.column_type()));
                }
            }
            Self::PgReplicationSlots => {
                use replication_slots::reports::{SlotField, DATABASE_NAME_COLUMN};
                for &field in SlotField::OUTPUT {
                    visit(field.name(), Inline(field.column_type()));
                    if field == SlotField::Database {
                        visit(DATABASE_NAME_COLUMN, Inline(ColumnType::Name));
                    }
                }
            }
            Self::PgStatReplicationSlots => {
                for &field in replication_slots::reports::CounterField::OUTPUT {
                    visit(field.name(), Inline(field.column_type()));
                }
            }
            Self::PgStatSubscription | Self::PgStatSubscriptionStats => {
                use subscriptions::reports::{CounterField, WorkerField};
                visit(
                    WorkerField::Subscription.name(),
                    Inline(WorkerField::Subscription.column_type()),
                );
                visit(
                    subscriptions::SubscriptionAttribute::Name.name(),
                    Inline(ColumnType::Name),
                );
                if self == Self::PgStatSubscription {
                    for field in WorkerField::VIEW {
                        visit(field.name(), Inline(field.column_type()));
                    }
                } else {
                    for field in CounterField::VIEW {
                        visit(field.name(), Inline(field.column_type()));
                    }
                }
            }
            Self::PgSubscriptionRel => columns![
                "srsubid" => Inline(ColumnType::Oid),
                "srrelid" => Inline(ColumnType::Oid),
                "srsubstate" => Inline(ColumnType::InternalChar),
                "srsublsn" => Inline(ColumnType::LogSequenceNumber),
            ],
            Self::PgReplicationOrigin => columns![
                "roident" => Inline(ColumnType::Oid),
                "roname" => Inline(ColumnType::Text),
            ],
            Self::PgPublication => columns![
                "oid" => Inline(ColumnType::Oid),
                "pubname" => Inline(ColumnType::Name),
                "pubowner" => Inline(ColumnType::Oid),
                "puballtables" => Inline(ColumnType::Boolean),
                "pubinsert" => Inline(ColumnType::Boolean),
                "pubupdate" => Inline(ColumnType::Boolean),
                "pubdelete" => Inline(ColumnType::Boolean),
                "pubtruncate" => Inline(ColumnType::Boolean),
                "pubviaroot" => Inline(ColumnType::Boolean),
                "pubgencols" => Inline(ColumnType::InternalChar),
            ],
            Self::PgPublicationNamespace => columns![
                "oid" => Inline(ColumnType::Oid),
                "pnpubid" => Inline(ColumnType::Oid),
                "pnnspid" => Inline(ColumnType::Oid),
            ],
            Self::PgPublicationRel => columns![
                "oid" => Inline(ColumnType::Oid),
                "prpubid" => Inline(ColumnType::Oid),
                "prrelid" => Inline(ColumnType::Oid),
                "prqual" => Inline(ColumnType::PgNodeTree),
                "prattrs" => Inline(ColumnType::Int2Vector),
            ],
            Self::PgPublicationTables => columns![
                "pubname" => Inline(ColumnType::Name),
                "schemaname" => Inline(ColumnType::Name),
                "tablename" => Inline(ColumnType::Name),
                "attnames" => Array(ColumnType::Name),
                "rowfilter" => Inline(ColumnType::Text),
            ],
            Self::PgStatisticExt => columns![
                "oid" => Inline(ColumnType::Oid),
                "stxrelid" => Inline(ColumnType::Oid),
                "stxname" => Inline(ColumnType::Name),
                "stxnamespace" => Inline(ColumnType::Oid),
                "stxowner" => Inline(ColumnType::Oid),
                "stxkeys" => Inline(ColumnType::Int2Vector),
                "stxstattarget" => Inline(ColumnType::SmallInteger),
                "stxkind" => Array(ColumnType::InternalChar),
                "stxexprs" => Inline(ColumnType::PgNodeTree),
            ],
            Self::PgCollation => columns![
                "oid" => Inline(ColumnType::Oid),
                "collname" => Inline(ColumnType::Name),
                "collnamespace" => Inline(ColumnType::Oid),
                "collowner" => Inline(ColumnType::Oid),
                "collprovider" => Inline(ColumnType::InternalChar),
                "collisdeterministic" => Inline(ColumnType::Boolean),
                "collencoding" => Inline(ColumnType::Integer),
                "collcollate" => Inline(ColumnType::Text),
                "collctype" => Inline(ColumnType::Text),
                "colllocale" => Inline(ColumnType::Text),
                "collicurules" => Inline(ColumnType::Text),
                "collversion" => Inline(ColumnType::Text),
            ],
            Self::PgSequence => columns![
                "seqrelid" => Inline(ColumnType::Oid),
                "seqtypid" => Inline(ColumnType::Oid),
                "seqstart" => Inline(ColumnType::BigInteger),
                "seqincrement" => Inline(ColumnType::BigInteger),
                "seqmax" => Inline(ColumnType::BigInteger),
                "seqmin" => Inline(ColumnType::BigInteger),
                "seqcache" => Inline(ColumnType::BigInteger),
                "seqcycle" => Inline(ColumnType::Boolean),
            ],
            Self::PgSequences => columns![
                "schemaname" => Inline(ColumnType::Name),
                "sequencename" => Inline(ColumnType::Name),
                "sequenceowner" => Inline(ColumnType::Name),
                "data_type" => Inline(ColumnType::Regtype),
                "start_value" => Inline(ColumnType::BigInteger),
                "min_value" => Inline(ColumnType::BigInteger),
                "max_value" => Inline(ColumnType::BigInteger),
                "increment_by" => Inline(ColumnType::BigInteger),
                "cycle" => Inline(ColumnType::Boolean),
                "cache_size" => Inline(ColumnType::BigInteger),
                "last_value" => Inline(ColumnType::BigInteger),
            ],
            Self::AGGraph => columns![
                "graphid" => Inline(ColumnType::Oid),
                "name" => Inline(ColumnType::Name),
                "namespace" => Inline(ColumnType::Regnamespace),
            ],
            Self::AGLabel => columns![
                "name" => Inline(ColumnType::Name),
                "graph" => Inline(ColumnType::Oid),
                "id" => Domain(ag_catalog_type_oid(LABEL_ID)),
                "kind" => Domain(ag_catalog_type_oid(LABEL_KIND)),
                "relation" => Inline(ColumnType::Regclass),
                "seq_name" => Inline(ColumnType::Name),
            ],
        }
    }
}

fn ag_catalog_domain(name: &str) -> ColumnType {
    system_catalog_domain(ag_catalog_type_oid(name)).expect("AGE catalog type declaration")
}

pub use uqa_sql_types::catalog::system::ag_catalog_type_oid;
use uqa_sql_types::catalog::system::{age_array_type_oid, LABEL_ID, LABEL_KIND};

/// AGE `label_id`: `int NOT NULL CHECK (VALUE > 0 AND VALUE <= 65535)`.
pub fn ag_label_id() -> ColumnType {
    ag_catalog_domain(LABEL_ID)
}

/// AGE `label_kind`: `"char" NOT NULL CHECK (VALUE = 'v' OR VALUE = 'e')`.
pub fn ag_label_kind() -> ColumnType {
    ag_catalog_domain(LABEL_KIND)
}

/// Internal type carrier for AGE's fixed-width `graphid` base type.
pub fn age_graphid() -> ColumnType {
    AGEBaseType::GraphID.column_type()
}

/// Internal type carrier for AGE's annotated `agtype` base type.
pub fn age_agtype() -> ColumnType {
    AGEBaseType::Value.column_type()
}

pub fn ag_catalog_domains() -> Vec<ColumnType> {
    vec![ag_label_id(), ag_label_kind()]
}

pub use uqa_sql_types::catalog::system::system_catalog_domain;

pub fn information_schema_domains() -> Vec<ColumnType> {
    info::ALL
        .into_iter()
        .map(uqa_sql_types::catalog::system::SystemDomain::project)
        .collect()
}

fn information_routines_columns(visit: &mut dyn FnMut(&'static str, CatalogColumnType)) {
    macro_rules! columns {
        ($($name:literal => $ty:expr),* $(,)?) => {
            { $(visit($name, $ty);)* }
        };
    }

    columns![
        "specific_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "specific_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "specific_name" => Domain(info::SQL_IDENTIFIER.oid),
        "routine_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "routine_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "routine_name" => Domain(info::SQL_IDENTIFIER.oid),
        "routine_type" => Domain(info::CHARACTER_DATA.oid),
        "module_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "module_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "module_name" => Domain(info::SQL_IDENTIFIER.oid),
        "udt_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "udt_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "udt_name" => Domain(info::SQL_IDENTIFIER.oid),
        "data_type" => Domain(info::CHARACTER_DATA.oid),
        "character_maximum_length" => Domain(info::CARDINAL_NUMBER.oid),
        "character_octet_length" => Domain(info::CARDINAL_NUMBER.oid),
        "character_set_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "character_set_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "character_set_name" => Domain(info::SQL_IDENTIFIER.oid),
        "collation_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "collation_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "collation_name" => Domain(info::SQL_IDENTIFIER.oid),
        "numeric_precision" => Domain(info::CARDINAL_NUMBER.oid),
        "numeric_precision_radix" => Domain(info::CARDINAL_NUMBER.oid),
        "numeric_scale" => Domain(info::CARDINAL_NUMBER.oid),
        "datetime_precision" => Domain(info::CARDINAL_NUMBER.oid),
        "interval_type" => Domain(info::CHARACTER_DATA.oid),
        "interval_precision" => Domain(info::CARDINAL_NUMBER.oid),
        "type_udt_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "type_udt_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "type_udt_name" => Domain(info::SQL_IDENTIFIER.oid),
        "scope_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "scope_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "scope_name" => Domain(info::SQL_IDENTIFIER.oid),
        "maximum_cardinality" => Domain(info::CARDINAL_NUMBER.oid),
        "dtd_identifier" => Domain(info::SQL_IDENTIFIER.oid),
        "routine_body" => Domain(info::CHARACTER_DATA.oid),
        "routine_definition" => Domain(info::CHARACTER_DATA.oid),
        "external_name" => Domain(info::CHARACTER_DATA.oid),
        "external_language" => Domain(info::CHARACTER_DATA.oid),
        "parameter_style" => Domain(info::CHARACTER_DATA.oid),
        "is_deterministic" => Domain(info::YES_OR_NO.oid),
        "sql_data_access" => Domain(info::CHARACTER_DATA.oid),
        "is_null_call" => Domain(info::YES_OR_NO.oid),
        "sql_path" => Domain(info::CHARACTER_DATA.oid),
        "schema_level_routine" => Domain(info::YES_OR_NO.oid),
        "max_dynamic_result_sets" => Domain(info::CARDINAL_NUMBER.oid),
        "is_user_defined_cast" => Domain(info::YES_OR_NO.oid),
        "is_implicitly_invocable" => Domain(info::YES_OR_NO.oid),
        "security_type" => Domain(info::CHARACTER_DATA.oid),
        "to_sql_specific_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "to_sql_specific_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "to_sql_specific_name" => Domain(info::SQL_IDENTIFIER.oid),
        "as_locator" => Domain(info::YES_OR_NO.oid),
        "created" => Domain(info::TIME_STAMP.oid),
        "last_altered" => Domain(info::TIME_STAMP.oid),
        "new_savepoint_level" => Domain(info::YES_OR_NO.oid),
        "is_udt_dependent" => Domain(info::YES_OR_NO.oid),
        "result_cast_from_data_type" => Domain(info::CHARACTER_DATA.oid),
        "result_cast_as_locator" => Domain(info::YES_OR_NO.oid),
        "result_cast_char_max_length" => Domain(info::CARDINAL_NUMBER.oid),
        "result_cast_char_octet_length" => Domain(info::CARDINAL_NUMBER.oid),
        "result_cast_char_set_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_char_set_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_char_set_name" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_collation_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_collation_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_collation_name" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_numeric_precision" => Domain(info::CARDINAL_NUMBER.oid),
        "result_cast_numeric_precision_radix" => Domain(info::CARDINAL_NUMBER.oid),
        "result_cast_numeric_scale" => Domain(info::CARDINAL_NUMBER.oid),
        "result_cast_datetime_precision" => Domain(info::CARDINAL_NUMBER.oid),
        "result_cast_interval_type" => Domain(info::CHARACTER_DATA.oid),
        "result_cast_interval_precision" => Domain(info::CARDINAL_NUMBER.oid),
        "result_cast_type_udt_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_type_udt_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_type_udt_name" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_scope_catalog" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_scope_schema" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_scope_name" => Domain(info::SQL_IDENTIFIER.oid),
        "result_cast_maximum_cardinality" => Domain(info::CARDINAL_NUMBER.oid),
        "result_cast_dtd_identifier" => Domain(info::SQL_IDENTIFIER.oid),
    ];
}

#[cfg(test)]
mod tests;

pub mod analysis;

pub mod array_type_names;
pub(crate) mod name;

pub mod base_type;
pub mod composite_type;
pub mod domain;
pub mod enum_type;
pub mod events;
pub mod foreign_server;
pub mod foreign_user_mapping;
pub mod foreign_wrapper;
pub mod function_syntax;
pub mod index;
pub mod range_type;
pub mod roles;
pub mod shell_type;

/// Namespaces the engine implements without a durable schema row: the
/// `PostgreSQL` system schemas and the Apache AGE catalog schema.
pub fn is_virtual_system_schema(name: &str) -> bool {
    matches!(
        name,
        PG_CATALOG_SCHEMA | "information_schema" | AG_CATALOG_SCHEMA
    )
}

pub mod view;

pub mod session;

pub mod constraints;

pub mod dependencies;

pub const DATABASE_NAME: &str = databases::CURRENT.name;
pub const DATABASE_OID: i64 = databases::CURRENT.oid as i64;

pub mod stored_ast;

pub mod regrole_dependencies;

pub mod graph_oids;
pub mod relation_attributes;
pub mod relation_oids;
pub mod temporary_namespace;

pub mod row_security;
pub mod security;
pub mod security_labels;

pub mod publications;
pub mod replication_origins;
pub mod replication_slots;
pub mod statistics;
pub mod stored_view;
pub mod subscriptions;
pub mod wal_activity;

pub mod errors;

pub mod sequence_functions;

pub mod json_path;

pub mod scalar_bindings;
