//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind tuple-lock execution to catalog, transaction, and storage state.

use crate::{capabilities::query_scope::CTEScope, session::StatementReadSnapshot, Engine};
use std::sync::Arc;
use uqa_core::memory::{Produced, ProductionControl};
use uqa_core::DocId;
use uqa_execution::{
    query::locking::{
        context::{
            LockingCatalog, QueryRowLockSession, RowLockReadSource, RowLockScopeSource,
            RowRecheckBuilder,
        },
        RowLockContext,
    },
    row_locks::{retry_cache::RowLockRetryCache, RelationLockMode, RowLockAcquisition},
    PhysicalOperator,
};
use uqa_sql::{
    ast::{ColumnDef, RelationPersistence, TableKeyConstraint},
    plan::{QueryBlockPlan, QueryPlan},
    SQLError, SQLParam,
};
use uqa_storage::document_store::Document;

impl Engine {
    pub(crate) fn row_lock_context(&self) -> RowLockContext<'_, StatementReadSnapshot> {
        RowLockContext {
            catalog: self,
            projection: self.catalog_execution(),
            session: self,
            rows: self,
            scopes: self,
            recheck: self,
            cancellation: self.query_runtime_view().cancellation,
        }
    }
}
impl LockingCatalog for Engine {
    fn hierarchy_scan_tables_with_control(
        &self,
        table: &str,
        descendants: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<String>>, SQLError> {
        self.query_hierarchy_scan_tables_with_control(table, descendants, control)
    }
    fn resolve_relation_with_control(
        &self,
        name: &str,
        bound: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<uqa_sql::catalog::resolution::RelationResolution>, SQLError> {
        self.resolve_relation_kind_for_query_with_control(name, bound, control)
    }
    fn with_view_plan_with_control(
        &self,
        name: &str,
        control: &ProductionControl<'_>,
        read: &mut dyn FnMut(&QueryPlan) -> Result<(), SQLError>,
    ) -> Result<bool, SQLError> {
        Ok(self
            .with_view_definition_with_control(name, control, |_, view| {
                if view.kind != crate::StoredViewKind::View {
                    return Ok(false);
                }
                read(&view.definition.query)?;
                Ok(true)
            })?
            .unwrap_or(false))
    }
    fn view_exists_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        Ok(self
            .with_view_definition_with_control(name, control, |_, view| {
                Ok(view.kind == crate::StoredViewKind::View)
            })?
            .unwrap_or(false))
    }
    fn table_persistence(&self, name: &str) -> Result<Option<RelationPersistence>, String> {
        Engine::table_persistence(self, name).map_err(|error| error.to_string())
    }
    fn referenceable_keys(&self, table: &str) -> Result<Vec<TableKeyConstraint>, String> {
        Engine::referenceable_keys(self, table).map_err(|error| error.to_string())
    }
    fn table_columns(&self, table: &str) -> Result<Option<Vec<ColumnDef>>, String> {
        self.describe_table_in_execution(table)
            .map_err(|error| error.to_string())
    }
}
impl QueryRowLockSession for Engine {
    fn lock_relation(&self, table: &str, mode: RelationLockMode) -> Result<(), SQLError> {
        let oid = self.acquire_relation_for_statement(table, mode)?;
        if let (Some(oid), Some(transaction)) = (oid, self.current_command_counter()) {
            uqa_execution::mutation::statement_end::open_relation(&transaction, oid)?;
        }
        Ok(())
    }
    fn lock_catalog_tuple(
        &self,
        key: &uqa_execution::row_locks::shared_objects::CatalogTupleKey,
        strength: uqa_sql::ast::LockStrength,
        wait: uqa_sql::ast::LockWait,
        display_name: &str,
    ) -> Result<bool, SQLError> {
        use uqa_sql::ast::LockWait;
        self.prepare_transaction_lock_wait()?;
        if let Some((catalog, row)) = key.writable_row()? {
            let outcome =
                self.lock_row(&catalog.qualified_name(), row, strength, wait, display_name)?;
            return Ok(matches!(
                outcome,
                crate::row_locks::LockAcquire::Granted { .. }
            ));
        }
        match self.row_locks.acquire_catalog_tuple_mark(
            self.session_id,
            key,
            strength,
            self.temporary_relation_lock_marks()?,
            wait,
            &self.runtime.cancellation,
        )? {
            Some(guard) => {
                if guard.newly_acquired() {
                    self.assign_tuple_xid_in_frame()?;
                }
                guard.retain();
                Ok(true)
            }
            None if wait == LockWait::NoWait => {
                Err(uqa_execution::row_locks::lock_unavailable(display_name))
            }
            None => Ok(false),
        }
    }
    fn rollback_row_lock_acquisition(&self, acquisition: RowLockAcquisition) {
        Engine::rollback_row_lock_acquisition(self, acquisition);
    }
    fn row_changed_in_open_transaction(
        &self,
        table: &str,
        doc_id: DocId,
    ) -> Result<bool, SQLError> {
        Engine::row_changed_in_open_transaction(self, table, doc_id)
    }
    fn row_lock_change_requires_recheck(&self) -> Result<bool, SQLError> {
        Engine::row_lock_change_requires_recheck(self)
    }
    fn current_transaction_is_read_only(&self) -> bool {
        Engine::current_transaction_is_read_only(self)
    }
    fn statement_row_lock_cache(&self) -> Result<Arc<RowLockRetryCache>, SQLError> {
        Engine::statement_row_lock_cache(self)
    }
}
impl RowLockReadSource for Engine {
    fn get_document(&self, table: &str, doc_id: DocId) -> Result<Option<Document>, SQLError> {
        Engine::get_live_document(self, table, doc_id)
    }
    fn get_document_for_mutation(
        &self,
        table: &str,
        doc_id: DocId,
    ) -> Result<Option<Document>, SQLError> {
        Engine::get_document_for_mutation(self, table, doc_id)
    }
}
impl RowLockScopeSource<StatementReadSnapshot> for Engine {
    fn production_resources(&self) -> Result<uqa_core::memory::OwnedProductionControl, SQLError> {
        uqa_execution::query::relational::QueryExpressionFactory::production_resources(self)
    }

    fn current_routine_scope(&self) -> Result<CTEScope, SQLError> {
        crate::capabilities::query_scope::new_for_current_routine(self)
    }
    fn transition_relation_names_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<uqa_sql::binding::production::BindingNameSet, SQLError> {
        uqa_execution::mutation::triggers::current_transition_relation_names_with_control(control)
    }
}
impl RowRecheckBuilder<StatementReadSnapshot> for Engine {
    fn build_recheck<'a>(
        &'a self,
        statement: &QueryBlockPlan,
        params: &'a [SQLParam],
        ctes: &mut CTEScope,
        ordered: bool,
        projections: &[uqa_execution::query::PhysicalProjection],
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        uqa_execution::query::sources::recheck::build_row_lock_recheck_operator(
            &self.source_execution_context(),
            statement,
            params,
            ctes,
            ordered,
            projections,
        )
    }
}
