//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrow lock-target declarations and admit only selected storage names and leaf slots.

use super::{QueryPlan, SQLError, SourcePlan};
use crate::catalog::{CatalogReadView, RelationNameResolution};
use crate::query::CTEScope;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

pub(in crate::query::locking) struct LockLeaf<'a> {
    /// Physical range slot used to follow a row through the execution plan.
    pub(in crate::query::locking) scan_qualifier: &'a str,
    pub(in crate::query::locking) storage_name: Produced<String>,
    /// SQL range identifier. Anonymous sources expose no identifier.
    pub(in crate::query::locking) exposed_name: &'a str,
    pub(in crate::query::locking) kind: LockLeafKind<'a>,
    pub(in crate::query::locking) nullable: bool,
}

pub(in crate::query::locking) enum LockLeafKind<'a> {
    Base,
    View(&'a QueryPlan),
    Subquery(&'a QueryPlan),
    CTE,
    Values,
    Function,
    Foreign,
    Virtual { lockable: bool },
}

impl LockLeafKind<'_> {
    pub(in crate::query::locking) fn implicitly_lockable(&self) -> bool {
        matches!(
            self,
            Self::Base | Self::View(_) | Self::Subquery(_) | Self::Foreign | Self::Virtual { .. }
        )
    }
    pub(in crate::query::locking) fn carries_row_identity(&self) -> bool {
        matches!(
            self,
            Self::Base | Self::View(_) | Self::Subquery(_) | Self::Virtual { lockable: true }
        )
    }
    pub(in crate::query::locking) fn is_identity_source(&self) -> bool {
        matches!(self, Self::View(_) | Self::Subquery(_))
    }
}

struct LeafCollector<'a, 'c, S: Clone> {
    catalog: &'a CatalogReadView,
    resolution: &'c RelationNameResolution,
    ctes: &'c CTEScope<S>,
    output: ProductionVec<'c, LockLeaf<'a>>,
    control: ProductionControl<'c>,
}

pub(in crate::query::locking) fn collect_source_leaves<'a, S: Clone + Send + Sync + 'static>(
    source: &'a SourcePlan,
    nullable: bool,
    catalog: &'a CatalogReadView,
    resolution: &RelationNameResolution,
    ctes: &CTEScope<S>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<LockLeaf<'a>>>, SQLError> {
    let mut collector = LeafCollector {
        catalog,
        resolution,
        ctes,
        output: ProductionVec::new(*control),
        control: *control,
    };
    collector.visit(source, nullable)?;
    Ok(collector.output.finish()?)
}

impl<'a, S: Clone + Send + Sync + 'static> LeafCollector<'a, '_, S> {
    fn push(&mut self, leaf: LockLeaf<'a>) -> Result<(), SQLError> {
        self.output.push_produced(
            self.control
                .finish(leaf, self.control.empty_reservation())?,
        )?;
        Ok(())
    }

    fn visit(&mut self, source: &'a SourcePlan, nullable: bool) -> Result<(), SQLError> {
        self.control.check()?;
        let mut leaf = LockLeaf {
            scan_qualifier: "",
            storage_name: self.control.copy_text("")?,
            exposed_name: "",
            kind: LockLeafKind::Values,
            nullable,
        };
        match source {
            SourcePlan::RetainedRows(_) => {}
            SourcePlan::Table {
                name,
                qualifier,
                alias,
                include_descendants,
                ..
            } => {
                return self.table(
                    name,
                    qualifier,
                    alias.as_deref(),
                    *include_descendants,
                    nullable,
                );
            }
            SourcePlan::Join {
                left, right, kind, ..
            } => {
                let (left_nullable, right_nullable) = kind.input_nullability(nullable);
                self.visit(left, left_nullable)?;
                return self.visit(right, right_nullable);
            }
            SourcePlan::Values { alias, .. } => {
                leaf.scan_qualifier = alias.as_deref().unwrap_or("");
            }
            SourcePlan::Function {
                output_name, alias, ..
            } => {
                leaf.scan_qualifier = alias.as_deref().unwrap_or(output_name);
                leaf.kind = LockLeafKind::Function;
            }
            SourcePlan::FunctionGroup {
                functions, alias, ..
            } => {
                let first = functions
                    .first()
                    .ok_or_else(|| SQLError::Internal("ROWS FROM group has no functions".into()))?;
                leaf.scan_qualifier = alias.as_deref().unwrap_or(&first.output_name);
                leaf.kind = LockLeafKind::Function;
            }
            SourcePlan::Subquery { body, alias, .. } => {
                leaf.scan_qualifier = alias.as_deref().unwrap_or("");
                leaf.kind = LockLeafKind::Subquery(body);
            }
        }
        leaf.exposed_name = leaf.scan_qualifier;
        self.push(leaf)
    }

    fn table(
        &mut self,
        name: &'a str,
        qualifier: &'a str,
        alias: Option<&'a str>,
        descendants: bool,
        nullable: bool,
    ) -> Result<(), SQLError> {
        let (kind, local) = self.classify(name, qualifier)?;
        let scan_qualifier = alias.unwrap_or(qualifier);
        let exposed_name = alias.unwrap_or(local);
        if matches!(kind, LockLeafKind::Base) {
            let tables = self.catalog.hierarchy_scan_tables_with_control(
                self.resolution,
                name,
                descendants,
                &self.control,
            )?;
            for storage in tables.iter() {
                self.push(LockLeaf {
                    scan_qualifier,
                    storage_name: self.control.copy_text(storage)?,
                    exposed_name,
                    kind: LockLeafKind::Base,
                    nullable,
                })?;
            }
            return Ok(());
        }
        self.push(LockLeaf {
            scan_qualifier,
            storage_name: self.control.copy_text(name)?,
            exposed_name,
            kind,
            nullable,
        })
    }

    fn classify(
        &self,
        name: &str,
        qualifier: &'a str,
    ) -> Result<(LockLeafKind<'a>, &'a str), SQLError> {
        if self.ctes.is_visible_cte(name) {
            return Ok((LockLeafKind::CTE, qualifier));
        }
        if let Some((identity, view)) =
            self.catalog
                .view_entry_resolved_with_control(self.resolution, name, &self.control)?
        {
            return Ok((LockLeafKind::View(&view.query), &identity.name));
        }
        if let Some((identity, _)) = self.catalog.foreign_table_entry_resolved_with_control(
            self.resolution,
            name,
            &self.control,
        )? {
            return Ok((LockLeafKind::Foreign, &identity.name));
        }
        if let Some((identity, _)) =
            self.catalog
                .table_entry_resolved_with_control(self.resolution, name, &self.control)?
        {
            return Ok((LockLeafKind::Base, &identity.name));
        }
        let relation = self.catalog.virtual_relation_resolved_with_control(
            self.resolution,
            name,
            &self.control,
        )?;
        let lockable = relation.is_some_and(uqa_sql::catalog::VirtualRelation::accepts_row_lock);
        Ok((
            LockLeafKind::Virtual { lockable },
            match relation {
                Some(system) => system.name(),
                None => qualifier,
            },
        ))
    }
}
