//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog statistics and retrieval access estimates with first-error preservation.

use crate::{ColumnStatistics, LocalAccessEstimate};
use std::sync::Arc;
use uqa_core::catalog_index::CatalogIndexSnapshot;
use uqa_sql::{
    ast::OperatorJoinRelations,
    semantics::volatility::{self, VolatilityCatalog},
    SQLError, ScalarExpr,
};

/// Retain the loaded table generation across its dependent metadata reads.
pub trait StatisticsTableState: Send + Sync {}

/// Loaded metadata needed to estimate relational access without depending on a storage provider.
pub trait PlannerStatisticsCatalog {
    fn cost_routines(&self) -> Option<&dyn uqa_sql::routines::RoutineResolution> {
        None
    }

    fn visit_model_source(
        &self,
        _target: uqa_sql::catalog::extensions::BoundModelScan,
        _visit: &mut uqa_sql::catalog::extensions::models::ModelSourceVisitor<'_>,
    ) -> Result<(), uqa_sql::SQLError> {
        Ok(())
    }

    /// Can the selected field index supply every demanded column of this range?
    fn index_covers_scan(
        &self,
        _block: &uqa_sql::plan::QueryBlockPlan,
        _field: &str,
        _control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, uqa_sql::SQLError> {
        Ok(false)
    }
    fn placed_filters(
        &self,
        _block: &uqa_sql::plan::QueryBlockPlan,
        _source: &uqa_sql::plan::SourcePlan,
        _control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<crate::filter_pushdown::FilterPlacement>, SQLError> {
        Ok(None)
    }
    fn subquery_key_domain(
        &self,
        _query: &uqa_sql::plan::QueryPlan,
        _control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_sql::catalog::index::lookup::EqualityDomain>, SQLError> {
        Ok(None)
    }
    fn lookup_column(
        &self,
        _table: &str,
        _field: &str,
    ) -> Result<Option<uqa_sql::catalog::index::lookup::LookupColumn>, SQLError> {
        Ok(None)
    }
    fn storage_table(&self, table: &str)
        -> Result<Option<Arc<dyn StatisticsTableState>>, SQLError>;
    fn hierarchy_scan_tables(&self, table: &str) -> Result<Vec<String>, SQLError>;
    /// Population last measured by a catalog operation. A newly created relation may have no sample.
    fn measured_relation_rows(&self, _table: &str) -> Result<Option<u64>, SQLError> {
        Ok(None)
    }
    /// Declaration and published statistics for the same relation generation.
    fn heap_columns(
        &self,
        _table: &str,
    ) -> Result<Option<crate::cardinality::HeapColumns>, SQLError> {
        Ok(None)
    }

    /// Read the table and the index selected for a column from one relation generation.
    fn scan_columns(
        &self,
        table: &str,
        _field: &str,
    ) -> Result<Option<crate::cardinality::HeapColumns>, SQLError> {
        self.heap_columns(table)
    }
    fn table_row_count(&self, table: &str) -> Result<u64, SQLError>;
    fn column_statistics(&self, table: &str) -> Result<ColumnStatistics, SQLError>;
    fn resolved_table_name(&self, table: &str) -> Result<Option<String>, SQLError>;
    fn catalog_indexes(&self) -> Result<CatalogIndexSnapshot, SQLError>;
}
/// Access estimates supplied by the retrieval planner selected by the composition boundary.
pub trait RetrievalSourceCosting {
    fn operator_join_access(
        &self,
        name: &str,
        relations: Option<&OperatorJoinRelations>,
        args: &[ScalarExpr],
    ) -> Result<LocalAccessEstimate, SQLError>;
    fn local_access(
        &self,
        table: &str,
        predicate: &ScalarExpr,
    ) -> Result<Option<LocalAccessEstimate>, SQLError>;
}
#[derive(Clone, Copy)]
pub struct StatementStatisticsContext<'a> {
    pub catalog: &'a dyn PlannerStatisticsCatalog,
    pub volatility: &'a dyn VolatilityCatalog,
    pub retrieval: &'a dyn RetrievalSourceCosting,
}
pub(super) struct CatalogSourceStatistics<'a, 'c> {
    pub(super) context: StatementStatisticsContext<'a>,
    pub(super) error: &'a std::cell::RefCell<Option<SQLError>>,
    pub(super) production: uqa_core::memory::ProductionControl<'c>,
}

impl CatalogSourceStatistics<'_, '_> {
    fn record_error(&self, error: SQLError) {
        if self.error.borrow().is_none() {
            *self.error.borrow_mut() = Some(error);
        }
    }

    fn with_statistics_table<T>(
        &self,
        table: &str,
        read: impl FnOnce(&dyn PlannerStatisticsCatalog) -> Result<T, SQLError>,
    ) -> Option<T> {
        let catalog = self.context.catalog;
        let result = match catalog.storage_table(table) {
            Ok(Some(_generation)) => read(catalog),
            Ok(None) => return None,
            Err(error) => Err(error),
        };
        result.map_err(|error| self.record_error(error)).ok()
    }
}

impl crate::SourceStatistics for CatalogSourceStatistics<'_, '_> {
    fn cost_routines(&self) -> Option<&dyn uqa_sql::routines::RoutineResolution> {
        self.context.catalog.cost_routines()
    }

    fn visit_model_source(
        &self,
        target: uqa_sql::catalog::extensions::BoundModelScan,
        visit: &mut uqa_sql::catalog::extensions::models::ModelSourceVisitor<'_>,
    ) -> Result<(), uqa_sql::SQLError> {
        self.context.catalog.visit_model_source(target, visit)
    }

    fn index_covers_scan(
        &self,
        block: &uqa_sql::plan::QueryBlockPlan,
        field: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, uqa_sql::SQLError> {
        self.context
            .catalog
            .index_covers_scan(block, field, control)
    }
    fn placed_filters(
        &self,
        block: &uqa_sql::plan::QueryBlockPlan,
        source: &uqa_sql::plan::SourcePlan,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<crate::filter_pushdown::FilterPlacement>, SQLError> {
        self.context.catalog.placed_filters(block, source, control)
    }
    fn subquery_key_domain(
        &self,
        query: &uqa_sql::plan::QueryPlan,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_sql::catalog::index::lookup::EqualityDomain>, SQLError> {
        self.context.catalog.subquery_key_domain(query, control)
    }
    fn lookup_column(
        &self,
        table: &str,
        field: &str,
    ) -> Option<uqa_sql::catalog::index::lookup::LookupColumn> {
        self.context
            .catalog
            .lookup_column(table, field)
            .unwrap_or_else(|error| {
                self.record_error(error);
                None
            })
    }
    fn relation_row_count(&self, table: &str) -> Option<u64> {
        self.with_statistics_table(table, |catalog| hierarchy_row_count(catalog, table))
    }

    fn heap_columns(
        &self,
        table: &str,
    ) -> Result<Option<crate::cardinality::HeapColumns>, SQLError> {
        self.context.catalog.heap_columns(table)
    }

    fn scan_columns(
        &self,
        table: &str,
        field: &str,
    ) -> Result<Option<crate::cardinality::HeapColumns>, SQLError> {
        self.context.catalog.scan_columns(table, field)
    }

    fn relation_statistics(&self, table: &str) -> Option<crate::RelationStats> {
        self.with_statistics_table(table, |catalog| {
            // Read both parts under the same generation. If both fail, report
            // the hierarchy error first, in catalog read order.
            let rows = hierarchy_row_count(catalog, table);
            let columns = catalog.column_statistics(table);
            Ok(crate::RelationStats {
                row_count: rows?,
                columns: columns?,
            })
        })
    }

    fn source_access_estimate(
        &self,
        source: &crate::SourcePlan,
    ) -> Option<crate::LocalAccessEstimate> {
        if let Some((_, access)) = crate::optimizer::models::source_access(source) {
            return (access.outer_arguments == 0 && access.expression_arguments == 0).then_some(
                LocalAccessEstimate {
                    output_rows: access.work.rows as f64,
                    cost: access.costs.total.get(),
                    paradigm: crate::AccessParadigm::Model,
                },
            );
        }
        let crate::SourcePlan::Function {
            name,
            binding,
            relations,
            args,
            ..
        } = source
        else {
            return None;
        };
        if binding
            .as_ref()
            .is_some_and(|binding| !binding.builtin || binding.model_scan().is_some())
            || args.iter().any(|argument| {
                argument.contains_parameter()
                    || volatility::expr_contains_volatile_function(
                        self.context.volatility,
                        argument,
                    )
            })
        {
            return None;
        }
        let identity = name.to_ascii_lowercase();
        let lower = uqa_sql::semantics::builtin_function_dispatch_name(&identity);
        if !uqa_sql::registry::is_operator_join_table_function(&lower) {
            return None;
        }
        match self
            .context
            .retrieval
            .operator_join_access(&lower, relations.as_ref(), args)
        {
            Ok(estimate) => Some(estimate),
            Err(error) => {
                self.record_error(error);
                None
            }
        }
    }

    fn local_access_estimate(
        &self,
        table: &str,
        predicate: &uqa_sql::ScalarExpr,
    ) -> Option<crate::LocalAccessEstimate> {
        if volatility::expr_contains_volatile_function(self.context.volatility, predicate) {
            return None;
        }
        if predicate.contains_parameter() {
            return match super::parameterized::parameterized_access(self, table, predicate) {
                Ok(estimate) => estimate,
                Err(error) => {
                    self.record_error(error);
                    None
                }
            };
        }
        // Physical index declarations are keyed by the resolved table, including its schema.
        let resolved = match self.context.catalog.resolved_table_name(table) {
            Ok(Some(resolved)) => resolved,
            Ok(None) => return None,
            Err(error) => {
                self.record_error(error);
                return None;
            }
        };
        match self.context.retrieval.local_access(&resolved, predicate) {
            Ok(estimate) => estimate,
            Err(error) => {
                self.record_error(error);
                None
            }
        }
    }
}

fn hierarchy_row_count(
    catalog: &dyn PlannerStatisticsCatalog,
    table: &str,
) -> Result<u64, SQLError> {
    let mut total = 0_u64;
    for member in catalog.hierarchy_scan_tables(table)? {
        total = total
            .checked_add(catalog.table_row_count(&member)?)
            .ok_or_else(|| {
                SQLError::Internal(format!(
                    "optimizer hierarchy row count overflow for `{table}`"
                ))
            })?;
    }
    Ok(total)
}
