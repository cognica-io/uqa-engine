//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A lexical CTE shadows a physical index even when its output uses the same column names.

use super::{SourcePlan, SourceStatistics};
use crate::{CTEPlan, LocalAccessEstimate, RelationStats};
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    binding::production::BindingNameSet, catalog::index::lookup::LookupColumn, SQLError, ScalarExpr,
};

pub(super) struct JoinStatistics<'a> {
    parent: &'a dyn SourceStatistics,
    names: BindingNameSet,
}

impl<'a> JoinStatistics<'a> {
    pub(super) fn new(
        parent: &'a dyn SourceStatistics,
        ctes: &[CTEPlan],
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut names = BindingNameSet::new();
        for cte in ctes {
            names.insert_with_control(&cte.name, control)?;
        }
        Ok(Self { parent, names })
    }

    fn shadows(&self, name: &str) -> bool {
        uqa_sql::semantics::cte_reference_name(name).is_some_and(|name| self.names.contains(&name))
    }

    pub(super) fn selected(&self) -> &dyn SourceStatistics {
        if self.names.is_empty() {
            self.parent
        } else {
            self
        }
    }
}

impl SourceStatistics for JoinStatistics<'_> {
    fn cost_routines(&self) -> Option<&dyn uqa_sql::routines::RoutineResolution> {
        self.parent.cost_routines()
    }

    fn visit_model_source(
        &self,
        target: uqa_sql::catalog::extensions::BoundModelScan,
        visit: &mut uqa_sql::catalog::extensions::models::ModelSourceVisitor<'_>,
    ) -> Result<(), uqa_sql::SQLError> {
        self.parent.visit_model_source(target, visit)
    }

    fn relation_row_count(&self, name: &str) -> Option<u64> {
        self.parent.relation_row_count(name)
    }
    fn relation_statistics(&self, name: &str) -> Option<RelationStats> {
        self.parent.relation_statistics(name)
    }
    fn source_access_estimate(&self, source: &SourcePlan) -> Option<LocalAccessEstimate> {
        self.parent.source_access_estimate(source)
    }
    fn local_access_estimate(
        &self,
        name: &str,
        predicate: &ScalarExpr,
    ) -> Option<LocalAccessEstimate> {
        self.parent.local_access_estimate(name, predicate)
    }
    fn heap_columns(
        &self,
        name: &str,
    ) -> Result<Option<crate::cardinality::HeapColumns>, uqa_sql::SQLError> {
        if self.shadows(name) {
            return Ok(None);
        }
        self.parent.heap_columns(name)
    }

    fn scan_columns(
        &self,
        name: &str,
        field: &str,
    ) -> Result<Option<crate::cardinality::HeapColumns>, uqa_sql::SQLError> {
        if self.shadows(name) {
            return Ok(None);
        }
        self.parent.scan_columns(name, field)
    }

    fn index_covers_scan(
        &self,
        block: &uqa_sql::plan::QueryBlockPlan,
        field: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, uqa_sql::SQLError> {
        if let Some(SourcePlan::Table { name, .. }) = &block.from {
            if self.shadows(name) {
                return Ok(false);
            }
        }
        self.parent.index_covers_scan(block, field, control)
    }
    fn heap_estimate(
        &self,
        name: &str,
        current: u64,
        field: &str,
    ) -> Result<Option<crate::cardinality::HeapEstimate>, SQLError> {
        if self.shadows(name) {
            return Ok(None);
        }
        self.parent.heap_estimate(name, current, field)
    }
    fn lookup_column(&self, name: &str, field: &str) -> Option<LookupColumn> {
        if self.shadows(name) {
            return None;
        }
        self.parent.lookup_column(name, field)
    }
}
