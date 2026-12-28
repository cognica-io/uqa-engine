//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Virtual `pg_catalog` relation builders.

pub(super) mod aggregates;
mod attributes;
pub(super) mod casts;
pub(super) mod collations;
mod composites;
mod constraint_definitions;
mod constraints;
pub(super) mod conversions;
pub(super) mod default_acl;
pub(super) mod descriptors;
pub(super) mod extended_statistics;
pub(super) mod extensions;
pub(crate) mod foreign;
mod indexes;
pub(super) mod init_privs;
pub(super) mod large_objects;
pub(super) mod parameter_acl;
pub(super) mod publications;
mod subscriptions;
pub(super) mod text_search;
pub(super) mod transforms;
pub(in crate::catalog) use indexes::IndexRelations;
pub(crate) use indexes::{
    catalog_index_by_name, catalog_index_by_oid, catalog_index_for_constraint,
};
mod languages;
pub(super) mod operator_classes;
pub(super) mod operators;
mod relations;
pub(super) use relations::{build_pg_tablespace, table_reloptions};
mod roles;
mod row_types;
mod sequences;
pub(super) mod statistics;
pub(in crate::catalog::projection) mod system_indexes;
mod types;
pub use attributes::{
    attrdef_catalog_oid, attribute_default_oids, build_pg_attrdef, build_pg_attribute,
};
pub use composites::composite_class_rows;
pub use constraint_definitions::pg_get_constraintdef_value;
pub use constraints::build_pg_constraint;
pub(crate) use constraints::build_requested_pg_constraint;
pub(crate) use constraints::visit_table_constraint_tuples;
pub(crate) use constraints::{constraint_index_oid, constraint_parent_oid, constraint_row_oid};
pub(super) use extensions::extension_class_row;
pub use extensions::{
    build_pg_available_extension_versions, build_pg_available_extensions, build_pg_extension,
};
pub(crate) use indexes::legacy::catalog_index_relations as legacy_index_relations;
pub use indexes::{
    build_pg_index, build_pg_indexes, catalog_index_relations, CatalogIndexRelation,
};
pub use languages::build_pg_language;
pub(super) use languages::language_class_row;
pub use relations::{
    build_pg_database, build_pg_matviews, build_pg_tables, build_pg_views, pg_class_catalog_row,
    pg_class_row, pg_class_row_with_lifecycle, relation_identity_for_oid, table_relation_oid_from,
    table_rowtype_oid_from,
};
pub use roles::{
    build_pg_auth_members, build_pg_authid, build_pg_db_role_setting, build_pg_group,
    build_pg_roles, build_pg_shadow, build_pg_user,
};
pub(super) use sequences::visit_sequence_definitions;
pub use sequences::{build_pg_sequence, build_pg_sequences};
pub use types::build_pg_range_with_catalog;
pub use types::{build_pg_enum, build_pg_type_without_defaults};
pub(crate) use types::{
    build_requested_pg_type, builtin_accepts_cast, builtin_accepts_transform,
    builtin_type_is_pseudo,
};
pub(super) use types::{builtin_type_identity_by_name, builtin_type_oid_in_use};
pub use uqa_sql::catalog::access_methods::index_access_method_oid;

pub(super) fn replication_rows(
    context: &crate::catalog::context::CatalogContext<'_>,
    catalog: &crate::catalog::CatalogReadView,
    request: &super::CatalogRequest,
    relation: super::VirtualRelation,
) -> Result<Option<Vec<uqa_sql::ResultRow>>, uqa_sql::SQLError> {
    use super::cumulative_statistics::{
        server::required,
        subscriptions::{subscription_activity, subscription_stats},
    };
    use super::helpers::rows::{int_value, row, str_value};
    if let Some(rows) = super::activity::wal::rows(context, catalog, relation)? {
        return Ok(Some(rows));
    }
    if let Some(rows) = crate::catalog::replication_slots::rows(context, relation)? {
        return Ok(Some(rows));
    }
    if matches!(
        relation,
        super::VirtualRelation::PgStatSubscription
            | super::VirtualRelation::PgStatSubscriptionStats
    ) {
        let stats = required(context.session.statistics())?;
        return Ok(Some(
            if relation == super::VirtualRelation::PgStatSubscription {
                subscription_activity(catalog, stats)
            } else {
                subscription_stats(catalog, stats)
            },
        ));
    }
    if relation == super::VirtualRelation::PgSubscriptionRel {
        return Ok(Some(subscriptions::relations(catalog)));
    }
    if relation == super::VirtualRelation::PgSubscription {
        return subscriptions::rows(catalog).map(Some);
    }
    if relation == super::VirtualRelation::PgReplicationOrigin {
        return Ok(Some(
            catalog
                .snapshot()
                .definitions
                .replication_origins
                .iter()
                .map(|(name, id)| {
                    row([
                        ("roident", int_value(i64::from(id.oid().get()))),
                        ("roname", str_value(name)),
                    ])
                })
                .collect(),
        ));
    }
    publications::rows(context, catalog, request, relation)
}

#[cfg(test)]
pub(crate) use types::TYPE_PROJECTION_BUILDS;

pub(crate) use constraint_definitions::visit_domain_constraint_tuples;

pub(crate) use constraints::visit_foreign_constraint_tuples;
