//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project counters from the identities behind `pg_class`, `pg_index` and `pg_sequence`.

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
use crate::cumulative::{
    access::AccessCounts, blocks::BlockCounts, relations::RelationUsage, StatisticsView,
};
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
    TableIO(RelationScope),
    IndexIO(RelationScope),
    SequenceIO(RelationScope),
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
            VirtualRelation::PgStatIOAllTables => Self::TableIO(RelationScope::All),
            VirtualRelation::PgStatIOSysTables => Self::TableIO(RelationScope::System),
            VirtualRelation::PgStatIOUserTables => Self::TableIO(RelationScope::User),
            VirtualRelation::PgStatIOAllIndexes => Self::IndexIO(RelationScope::All),
            VirtualRelation::PgStatIOSysIndexes => Self::IndexIO(RelationScope::System),
            VirtualRelation::PgStatIOUserIndexes => Self::IndexIO(RelationScope::User),
            VirtualRelation::PgStatIOAllSequences => Self::SequenceIO(RelationScope::All),
            VirtualRelation::PgStatIOSysSequences => Self::SequenceIO(RelationScope::System),
            VirtualRelation::PgStatIOUserSequences => Self::SequenceIO(RelationScope::User),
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
        let mut rows = Vec::new();
        let scope = match self {
            Self::Tables(scope)
            | Self::TransactionTables(scope)
            | Self::Indexes(scope)
            | Self::TableIO(scope)
            | Self::IndexIO(scope) => scope,
            Self::SequenceIO(scope) => {
                crate::catalog::projection::pg_catalog::visit_sequence_definitions(
                    catalog,
                    |id, schema, name, _| {
                        session.check_interrupt()?;
                        if scope.includes(schema) {
                            let id = oid(id)?;
                            let blocks = stats.relation(id).blocks;
                            rows.push(row(relation_identity(id, schema, name).into_iter().chain(
                                [
                                    ("blks_read", Value::Int(blocks.reads)),
                                    ("blks_hit", Value::Int(blocks.hits)),
                                ],
                            )));
                        }
                        Ok(())
                    },
                )?;
                return Ok(rows);
            }
        };
        let indexes = group_indexes(catalog, resolution, session)?;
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
                    Self::Indexes(_) | Self::IndexIO(_) if !partitioned => {
                        table.add_indexes(stats, &mut rows, matches!(self, Self::IndexIO(_)))?;
                    }
                    Self::TableIO(_) if !partitioned => rows.push(table.block_row(stats)?),
                    Self::TableIO(_) | Self::Indexes(_) | Self::IndexIO(_) => {}
                    Self::SequenceIO(_) => unreachable!("sequences have a separate catalog"),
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

fn relation_identity(id: u32, schema: &str, name: &str) -> [(&'static str, Value); 3] {
    [
        ("relid", Value::Int(i64::from(id))),
        ("schemaname", Value::Str(schema.into())),
        ("relname", Value::Str(name.into())),
    ]
}

impl Table<'_> {
    fn identity(&self) -> [(&'static str, Value); 3] {
        relation_identity(self.id, self.schema, self.name)
    }

    fn add_indexes(
        &self,
        stats: StatisticsView<'_>,
        rows: &mut Vec<ResultRow>,
        blocks: bool,
    ) -> Result<(), SQLError> {
        for index in self.indexes {
            let id = index.oid();
            let usage = stats.relation(oid(id)?);
            let identity = self.identity().into_iter().chain([
                ("indexrelid", Value::Int(id)),
                ("indexrelname", Value::Str(index.relation.name.clone())),
            ]);
            rows.push(if blocks {
                row(identity.chain([
                    ("idx_blks_read", Value::Int(usage.blocks.reads)),
                    ("idx_blks_hit", Value::Int(usage.blocks.hits)),
                ]))
            } else {
                row(identity.chain([
                    ("idx_scan", Value::Int(usage.access.scans)),
                    (
                        "last_idx_scan",
                        usage.last_scan.map_or(Value::Null, timestamp),
                    ),
                    ("idx_tup_read", Value::Int(usage.access.returned)),
                    ("idx_tup_fetch", Value::Int(usage.access.fetched)),
                ]))
            });
        }
        Ok(())
    }

    fn block_row(&self, stats: StatisticsView<'_>) -> Result<ResultRow, SQLError> {
        let heap = stats.relation(self.id).blocks;
        let mut total = BlockCounts::default();
        for index in self.indexes {
            total += stats.relation(oid(index.oid())?).blocks;
        }
        // The providers store large values inline or in provider-owned storage.
        // No separate TOAST relation participates in the `pg_class` left join.
        Ok(row(self.identity().into_iter().chain([
            ("heap_blks_read", Value::Int(heap.reads)),
            ("heap_blks_hit", Value::Int(heap.hits)),
            ("idx_blks_read", self.index_sum(total.reads)),
            ("idx_blks_hit", self.index_sum(total.hits)),
            ("toast_blks_read", Value::Null),
            ("toast_blks_hit", Value::Null),
            ("tidx_blks_read", Value::Null),
            ("tidx_blks_hit", Value::Null),
        ])))
    }

    // SUM over the left join is NULL for a relation with no indexes.
    fn index_sum(&self, n: i64) -> Value {
        if self.indexes.is_empty() {
            Value::Null
        } else {
            Value::Int(n)
        }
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
        let mut result = row(self.identity().into_iter().chain([
            ("seq_scan", Value::Int(heap.scans)),
            ("seq_tup_read", Value::Int(heap.returned)),
            ("idx_scan", self.index_sum(total.scans)),
            (
                "idx_tup_fetch",
                self.index_sum(total.fetched + heap.fetched),
            ),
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
