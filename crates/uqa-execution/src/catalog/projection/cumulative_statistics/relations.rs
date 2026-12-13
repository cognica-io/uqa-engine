//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project table and index counters from the same relation and index identities as `pg_class` and `pg_index`.

use crate::catalog::projection::{
    ag_catalog::{graph_catalog_entries, label_relation_oid},
    helpers::{
        oids::split_schema_name,
        rows::{row, timestamp},
    },
    pg_catalog::{catalog_index_relations, system_indexes, CatalogIndexRelation},
    view_relation_oid,
};
use crate::catalog::{
    services::CatalogSession, view::StoredViewKind, CatalogReadView, RelationNameResolution,
};
use crate::cumulative::{access::AccessCounts, relations::RelationUsage, StatisticsView};
use std::collections::HashMap;
use uqa_core::Value;
use uqa_sql::catalog::{
    resolution::RelationKind, temporary_namespace::TOAST_SCHEMA, VirtualRelation,
};
use uqa_sql::{ResultRow, SQLError};

#[derive(Clone, Copy)]
pub(in crate::catalog::projection) enum RelationScope {
    All,
    System,
    User,
}

impl RelationScope {
    fn includes(self, schema: &str) -> bool {
        // These are the namespace predicates of the system and user statistics views.
        let system = schema == VirtualRelation::PgClass.namespace()
            || schema == VirtualRelation::InformationSchemata.namespace()
            || schema.starts_with(TOAST_SCHEMA);
        match self {
            Self::All => true,
            Self::System => system,
            Self::User => !system,
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::catalog::projection) enum RelationView {
    Tables(RelationScope),
    TransactionTables(RelationScope),
    Indexes(RelationScope),
}

fn oid(value: i64) -> Result<u32, SQLError> {
    u32::try_from(value)
        .map_err(|_| SQLError::Internal("relation OID outside catalog range".into()))
}

type Indexes<'a> = HashMap<u32, Vec<&'a CatalogIndexRelation>>;

fn group_indexes<'a>(
    catalog: &'a CatalogReadView,
    resolution: &RelationNameResolution,
    session: &dyn CatalogSession,
) -> Result<Indexes<'a>, SQLError> {
    let mut grouped = Indexes::new();
    for index in catalog_index_relations(catalog, resolution)?
        .iter()
        .chain(system_indexes::indexes())
    {
        session.check_interrupt()?;
        let table = system_indexes::index_table(index, catalog, resolution)?;
        grouped.entry(oid(table.oid)?).or_default().push(index);
    }
    Ok(grouped)
}

impl RelationView {
    pub(in crate::catalog::projection) fn from_catalog(relation: VirtualRelation) -> Option<Self> {
        Some(match relation {
            VirtualRelation::PgStatAllTables => Self::Tables(RelationScope::All),
            VirtualRelation::PgStatSysTables => Self::Tables(RelationScope::System),
            VirtualRelation::PgStatUserTables => Self::Tables(RelationScope::User),
            VirtualRelation::PgStatXactAllTables => Self::TransactionTables(RelationScope::All),
            VirtualRelation::PgStatXactSysTables => Self::TransactionTables(RelationScope::System),
            VirtualRelation::PgStatXactUserTables => Self::TransactionTables(RelationScope::User),
            VirtualRelation::PgStatAllIndexes => Self::Indexes(RelationScope::All),
            VirtualRelation::PgStatSysIndexes => Self::Indexes(RelationScope::System),
            VirtualRelation::PgStatUserIndexes => Self::Indexes(RelationScope::User),
            _ => return None,
        })
    }

    pub(in crate::catalog::projection) fn rows(
        self,
        catalog: &CatalogReadView,
        resolution: &RelationNameResolution,
        session: &dyn CatalogSession,
    ) -> Result<Vec<ResultRow>, SQLError> {
        let Some(stats) = session.statistics() else {
            return Ok(Vec::new());
        };
        let indexes = group_indexes(catalog, resolution, session)?;
        let scope = match self {
            Self::Tables(scope) | Self::TransactionTables(scope) | Self::Indexes(scope) => scope,
        };
        let mut rows = Vec::new();
        let mut visit =
            |id: u32, schema: &str, name: &str, partitioned: bool| -> Result<(), SQLError> {
                session.check_interrupt()?;
                if !scope.includes(schema) {
                    return Ok(());
                }
                let table = Table {
                    id,
                    schema,
                    name,
                    indexes: indexes.get(&id).map_or(&[], Vec::as_slice),
                };
                match self {
                    Self::Indexes(_) => {
                        if !partitioned {
                            table.add_indexes(stats, &mut rows)?;
                        }
                    }
                    Self::Tables(_) => rows.push(table.table_row(stats, None)?),
                    Self::TransactionTables(_) => rows.push(table.table_row(stats, Some(session))?),
                }
                Ok(())
            };
        for &relation in VirtualRelation::ALL {
            if relation.relation_kind() == RelationKind::Table {
                visit(
                    oid(relation.oid())?,
                    relation.namespace(),
                    relation.name(),
                    false,
                )?;
            }
        }
        for (identity, table) in &catalog.snapshot().tables {
            visit(
                table.catalog_oids.relation,
                &identity.schema,
                &identity.name,
                table.hierarchy.partition_spec.is_some(),
            )?;
        }
        for graph in graph_catalog_entries(catalog)? {
            for label in &graph.labels {
                visit(
                    oid(label_relation_oid(catalog, &graph.name, label))?,
                    &graph.name,
                    &label.name,
                    false,
                )?;
            }
        }
        for (name, view) in catalog.views_of_kind(StoredViewKind::Materialized) {
            let (schema, name) = split_schema_name(&name)?;
            visit(oid(view_relation_oid(&view))?, &schema, &name, false)?;
        }
        Ok(rows)
    }
}

struct Table<'a> {
    id: u32,
    schema: &'a str,
    name: &'a str,
    indexes: &'a [&'a CatalogIndexRelation],
}

impl Table<'_> {
    fn identity(&self) -> [(&'static str, Value); 3] {
        [
            ("relid", Value::Int(i64::from(self.id))),
            ("schemaname", Value::Str(self.schema.into())),
            ("relname", Value::Str(self.name.into())),
        ]
    }

    fn add_indexes(
        &self,
        stats: StatisticsView<'_>,
        rows: &mut Vec<ResultRow>,
    ) -> Result<(), SQLError> {
        for index in self.indexes {
            let id = index.oid();
            let usage = stats.relation(oid(id)?);
            rows.push(row(self.identity().into_iter().chain([
                ("indexrelid", Value::Int(id)),
                ("indexrelname", Value::Str(index.relation.name.clone())),
                ("idx_scan", Value::Int(usage.access.scans)),
                (
                    "last_idx_scan",
                    usage.last_scan.map_or(Value::Null, timestamp),
                ),
                ("idx_tup_read", Value::Int(usage.access.returned)),
                ("idx_tup_fetch", Value::Int(usage.access.fetched)),
            ])));
        }
        Ok(())
    }

    fn table_row(
        &self,
        stats: StatisticsView<'_>,
        transaction: Option<&dyn CatalogSession>,
    ) -> Result<ResultRow, SQLError> {
        let (heap, tuples, published) = if let Some(session) = transaction {
            (
                stats.pending_access(self.id),
                stats.pending_tuples(self.id, session.active_tuples(self.id)),
                None,
            )
        } else {
            let usage = stats.relation(self.id);
            (usage.access, usage.tuples, Some(usage))
        };
        let mut total = AccessCounts::default();
        let mut last = None;
        for index in self.indexes {
            let id = oid(index.oid())?;
            if published.is_some() {
                let usage = stats.relation(id);
                total += usage.access;
                last = last.max(usage.last_scan);
            } else {
                total += stats.pending_access(id);
            }
        }
        // SUM over the left join is NULL for a relation with no indexes.
        let sum = |n| {
            if self.indexes.is_empty() {
                Value::Null
            } else {
                Value::Int(n)
            }
        };
        let mut result = row(self.identity().into_iter().chain([
            ("seq_scan", Value::Int(heap.scans)),
            ("seq_tup_read", Value::Int(heap.returned)),
            ("idx_scan", sum(total.scans)),
            ("idx_tup_fetch", sum(total.fetched + heap.fetched)),
            ("n_tup_ins", Value::Int(tuples.inserted)),
            ("n_tup_upd", Value::Int(tuples.updated)),
            ("n_tup_del", Value::Int(tuples.deleted)),
            ("n_tup_hot_upd", Value::Int(tuples.heap_only)),
            ("n_tup_newpage_upd", Value::Int(tuples.new_page)),
        ]));
        if let Some(usage) = published {
            add_published(&mut result, &usage, last);
        }
        Ok(result)
    }
}

fn add_published(result: &mut ResultRow, usage: &RelationUsage, last_index: Option<i64>) {
    for (key, value) in [
        (
            "last_seq_scan",
            usage.last_scan.map_or(Value::Null, timestamp),
        ),
        ("last_idx_scan", last_index.map_or(Value::Null, timestamp)),
        ("n_live_tup", Value::Int(usage.live)),
        ("n_dead_tup", Value::Int(usage.dead)),
        ("n_mod_since_analyze", Value::Int(usage.modified)),
        (
            "n_ins_since_vacuum",
            Value::Int(usage.inserted_since_vacuum),
        ),
        (
            "last_vacuum",
            usage.vacuum.last.map_or(Value::Null, timestamp),
        ),
        (
            "last_autovacuum",
            usage.autovacuum.last.map_or(Value::Null, timestamp),
        ),
        (
            "last_analyze",
            usage.analyze.last.map_or(Value::Null, timestamp),
        ),
        (
            "last_autoanalyze",
            usage.autoanalyze.last.map_or(Value::Null, timestamp),
        ),
        ("vacuum_count", Value::Int(usage.vacuum.count)),
        ("autovacuum_count", Value::Int(usage.autovacuum.count)),
        ("analyze_count", Value::Int(usage.analyze.count)),
        ("autoanalyze_count", Value::Int(usage.autoanalyze.count)),
        ("total_vacuum_time", usage.vacuum.total_time()),
        ("total_autovacuum_time", usage.autovacuum.total_time()),
        ("total_analyze_time", usage.analyze.total_time()),
        ("total_autoanalyze_time", usage.autoanalyze.total_time()),
    ] {
        result.insert(key.into(), value);
    }
}
