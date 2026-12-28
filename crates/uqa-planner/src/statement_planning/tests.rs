//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    statistics::CatalogSourceStatistics, PlannerStatisticsCatalog, RetrievalSourceCosting,
    StatementStatisticsContext, StatisticsTableState,
};
use crate::{ColumnStatistics, LocalAccessEstimate, SourceStatistics};
use std::{
    cell::RefCell,
    sync::{Arc, Weak},
};
use uqa_core::catalog_index::CatalogIndexSnapshot;
use uqa_sql::{
    ast::{FunctionBinding, FunctionVolatility, OperatorJoinRelations},
    plan::QueryPlan,
    semantics::volatility::VolatilityCatalog,
    SQLError, ScalarExpr,
};

struct TableGeneration;
impl StatisticsTableState for TableGeneration {}

struct FailingCatalog {
    table: RefCell<Option<Arc<TableGeneration>>>,
    retained: Weak<TableGeneration>,
    reads: RefCell<Vec<&'static str>>,
    rows: Option<u64>,
    cancel: Option<uqa_core::CancellationToken>,
}

impl FailingCatalog {
    fn new(rows: Option<u64>, cancel: Option<uqa_core::CancellationToken>) -> Self {
        let table = Arc::new(TableGeneration);
        Self {
            retained: Arc::downgrade(&table),
            table: RefCell::new(Some(table)),
            reads: RefCell::default(),
            rows,
            cancel,
        }
    }

    fn context(&self) -> StatementStatisticsContext<'_> {
        StatementStatisticsContext {
            catalog: self,
            volatility: self,
            retrieval: self,
        }
    }
}

impl PlannerStatisticsCatalog for FailingCatalog {
    fn storage_table(&self, _: &str) -> Result<Option<Arc<dyn StatisticsTableState>>, SQLError> {
        self.table
            .borrow_mut()
            .take()
            .map(|table| Some(table as Arc<dyn StatisticsTableState>))
            .ok_or_else(|| SQLError::Internal("later table lookup failed".into()))
    }

    fn hierarchy_scan_tables(&self, table: &str) -> Result<Vec<String>, SQLError> {
        assert!(self.retained.upgrade().is_some());
        self.reads.borrow_mut().push("hierarchy");
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        self.rows
            .map(|_| vec![table.to_owned()])
            .ok_or_else(|| SQLError::TypeMismatch("hierarchy metadata failed".into()))
    }

    fn table_row_count(&self, _: &str) -> Result<u64, SQLError> {
        assert!(self.retained.upgrade().is_some());
        self.reads.borrow_mut().push("rows");
        Ok(self.rows.expect("hierarchy discovery succeeded"))
    }

    fn column_statistics(&self, _: &str) -> Result<ColumnStatistics, SQLError> {
        assert!(self.retained.upgrade().is_some());
        self.reads.borrow_mut().push("columns");
        Err(SQLError::Internal("column metadata failed".into()))
    }

    fn resolved_table_name(&self, _: &str) -> Result<Option<String>, SQLError> {
        unreachable!("relation statistics do not resolve index targets")
    }

    fn catalog_indexes(&self) -> Result<CatalogIndexSnapshot, SQLError> {
        unreachable!("relation statistics do not read indexes")
    }
}

impl VolatilityCatalog for FailingCatalog {
    fn host_function_volatility(&self, _: &str) -> Option<FunctionVolatility> {
        unreachable!("relation statistics do not inspect functions")
    }

    fn routine_volatilities(
        &self,
        _: &str,
        _: Option<&FunctionBinding>,
    ) -> Option<Vec<FunctionVolatility>> {
        unreachable!("relation statistics do not inspect functions")
    }

    fn view_query(&self, _: &str) -> Result<Option<QueryPlan>, SQLError> {
        unreachable!("relation statistics do not rewrite views")
    }
}

impl RetrievalSourceCosting for FailingCatalog {
    fn operator_join_access(
        &self,
        _: &str,
        _: Option<&OperatorJoinRelations>,
        _: &[ScalarExpr],
    ) -> Result<LocalAccessEstimate, SQLError> {
        unreachable!("relation statistics do not cost operator joins")
    }

    fn local_access(
        &self,
        _: &str,
        _: &ScalarExpr,
    ) -> Result<Option<LocalAccessEstimate>, SQLError> {
        unreachable!("relation statistics do not cost retrieval access")
    }
}

#[test]
fn relation_statistics_retain_table_generation_and_first_failure() {
    let catalog = FailingCatalog::new(None, None);
    let error = RefCell::new(None);
    let statistics = CatalogSourceStatistics {
        context: catalog.context(),
        error: &error,
        production: uqa_core::memory::ProductionControl::uncontrolled(),
    };

    assert!(statistics.relation_statistics("items").is_none());
    assert_eq!(*catalog.reads.borrow(), ["hierarchy", "columns"]);
    assert!(catalog.retained.upgrade().is_none());
    assert!(statistics.relation_statistics("other").is_none());
    assert!(matches!(
        error.borrow().as_ref(),
        Some(SQLError::TypeMismatch(message)) if message == "hierarchy metadata failed"
    ));
}

#[test]
fn row_count_and_full_statistics_retain_the_table_through_their_last_read() {
    for full in [false, true] {
        let catalog = FailingCatalog::new(Some(37), None);
        let error = RefCell::new(None);
        let statistics = CatalogSourceStatistics {
            context: catalog.context(),
            error: &error,
            production: uqa_core::memory::ProductionControl::uncontrolled(),
        };
        if full {
            assert!(statistics.relation_statistics("items").is_none());
            assert_eq!(*catalog.reads.borrow(), ["hierarchy", "rows", "columns"]);
            assert!(matches!(
                error.borrow().as_ref(),
                Some(SQLError::Internal(message)) if message == "column metadata failed"
            ));
        } else {
            assert_eq!(statistics.relation_row_count("items"), catalog.rows);
            assert_eq!(*catalog.reads.borrow(), ["hierarchy", "rows"]);
            assert!(error.borrow().is_none());
        }
        assert!(catalog.retained.upgrade().is_none());
    }
}

#[test]
fn cost_catalog_failure_precedes_cancellation_observed_after_the_callback() {
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken,
    };
    for (original_cancelled, capture_nodes) in
        [(true, false), (false, false), (true, true), (false, true)]
    {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let budget = MemoryBudget::new(4096);
        let catalog = FailingCatalog::new(
            None,
            Some(if original_cancelled {
                original.clone()
            } else {
                invoking.clone()
            }),
        );
        let plan = uqa_sql::plan::UnifiedPlan::lower(
            uqa_sql::compile("SELECT value FROM items")
                .unwrap()
                .remove(0),
        );
        let context = catalog.context();
        let control = ProductionControl::new(&budget, &original, &invoking);
        let error = if capture_nodes {
            super::estimate_plan_nodes_with_control(context, &plan, &control).unwrap_err()
        } else {
            super::estimate_plan_with_control(context, &plan, &control).unwrap_err()
        };
        assert!(
            matches!(error, SQLError::TypeMismatch(message) if message == "hierarchy metadata failed")
        );
        assert_eq!(budget.used(), 0);
        assert!(catalog.retained.upgrade().is_none());
    }
}
