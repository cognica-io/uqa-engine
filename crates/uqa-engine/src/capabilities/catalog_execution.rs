//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Connect state-owned readers to the catalog executor's narrow services.

use super::SessionExecutionView;
use crate::Engine;
use uqa_execution::catalog::{
    context::CatalogContext,
    services::{CatalogNamespace, CatalogSession, RelationCounts},
    CatalogRecordSnapshot, NamedTupleStorage, RelationNameResolution,
};
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::catalog::session::{CursorMetadata, PreparedStatementMetadata};
use uqa_sql::SQLError;

impl SessionExecutionView<'_> {
    fn relation_name_resolution_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<RelationNameResolution>, SQLError> {
        control.check()?;
        self.session
            .namespace_snapshot(self.session_id)
            .capture_with_control(control)
    }
}

impl Engine {
    /// Publish a complete snapshot of the host's configuration for all sessions on this engine.
    /// File contents are diagnostic input only. They do not change authentication or session settings.
    pub fn set_server_configuration(&self, configuration: crate::ServerConfiguration) {
        *self.extensions.configuration.write() = configuration;
    }

    pub(crate) fn catalog_identity_reservation_context(
        &self,
    ) -> uqa_execution::catalog::identity::CatalogIdentityReservationContext<'_> {
        uqa_execution::catalog::identity::CatalogIdentityReservationContext {
            catalog: self,
            session: self,
            locks: self,
        }
    }

    pub(crate) fn catalog_execution(&self) -> CatalogContext<'_> {
        CatalogContext {
            catalog: self,
            session: self,
            namespaces: self,
            routines: self,
            expressions: self,
            counts: self,
            views: self,
            locks: &self.row_locks,
            cache: &self.runtime.regtype_output_cache,
        }
    }

    pub(crate) fn retain_catalog_rows_at(
        &self,
        snapshot: uqa_execution::catalog::CatalogReadView,
        selection: uqa_execution::catalog::large_objects::PageSelection<'_>,
        memory_pages: Option<
            &crate::state::CatalogGeneration<uqa_storage::large_object::MemoryLargeObjectPages>,
        >,
    ) -> Result<uqa_execution::catalog::CatalogReadView, SQLError> {
        use uqa_execution::catalog::large_objects::PageSource;

        if snapshot.has_large_object_pages() {
            return Ok(snapshot);
        }
        let control = self.query_retention_control()?;
        let Some(backend) = self.storage.backend.as_ref() else {
            let pages = memory_pages
                .cloned()
                .unwrap_or_else(|| self.durable.large_object_pages.snapshot());
            return Ok(snapshot.with_large_object_pages(PageSource::Memory(pages), control));
        };
        if !self.versioned_backend_transactions() {
            let pages = selection.capture(
                backend,
                &snapshot.snapshot().definitions.large_objects,
                &control,
            )?;
            return Ok(match pages {
                Some(pages) => snapshot.with_large_object_pages(pages, control),
                None => snapshot,
            });
        }
        let source = self.catalog_record_snapshot().retain(backend.as_ref())?;
        Ok(snapshot
            .with_retained_physical_catalog(source.catalog, control.clone())
            .with_large_object_pages(PageSource::Persistent(source.backend), control))
    }
}
impl CatalogSession for Engine {
    fn relation_observation(
        &self,
        owner: uqa_core::catalog_identity::CatalogObjectIdentity,
    ) -> Result<Option<uqa_execution::cumulative::RelationObservation>, SQLError> {
        self.session_execution_view().relation_observation(owner)
    }

    fn active_tuples(&self, oid: u32) -> uqa_execution::cumulative::relations::TupleCounts {
        self.session.active_tuples(oid)
    }

    fn replication_store(
        &self,
    ) -> Result<
        (
            uqa_execution::catalog::replication_origins::progress::Store<'_>,
            &uqa_core::CancellationToken,
        ),
        SQLError,
    > {
        Ok((self.storage.origin_store(), &self.runtime.cancellation))
    }

    fn statistics(&self) -> Option<uqa_execution::cumulative::StatisticsView<'_>> {
        Some(
            self.session
                .statistics_view(&self.statistics.cumulative)
                .with_checkpoints(
                    self.storage
                        .backend
                        .as_ref()
                        .and_then(|backend| backend.checkpoint_statistics()),
                ),
        )
    }

    fn configuration_records(
        &self,
        view: uqa_sql::catalog::server_configuration::ConfigurationView,
    ) -> uqa_sql::catalog::server_configuration::ConfigurationRecords {
        self.session_execution_view().configuration_records(view)
    }

    fn catalog_row_resources(&self) -> Result<uqa_core::memory::OwnedProductionControl, SQLError> {
        Ok(self
            .query_retention_control()?
            .production_control()
            .capture())
    }
    fn backend_memory_contexts(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_execution::catalog::backend_memory::BackendMemorySnapshot>, SQLError>
    {
        self.session.backend_memory_contexts(control).map(Some)
    }
    fn check_interrupt(&self) -> Result<(), uqa_core::QueryCancelled> {
        self.runtime.cancellation.check()
    }
    fn backend_session_id(&self) -> Option<u64> {
        Some(self.session_id)
    }
    fn current_role(&self) -> RoleReference {
        self.session_execution_view().current_role()
    }
    fn temporary_schema_name(&self) -> String {
        self.session_execution_view().temporary_schema_name()
    }
    fn relation_name_resolution(&self) -> RelationNameResolution {
        self.session_execution_view().relation_name_resolution()
    }

    fn relation_name_resolution_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<RelationNameResolution>, SQLError> {
        self.session_execution_view()
            .relation_name_resolution_with_control(control)
    }

    fn show_parameter(&self, name: &str) -> Result<(String, String), SQLError> {
        self.session_execution_view().show_parameter(name)
    }
    fn parameter_name_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<String>, SQLError> {
        self.session_execution_view()
            .parameter_name_with_control(name, control)
    }
    fn parameter_settings(&self) -> Vec<uqa_sql::semantics::parameters::setting::ParameterSetting> {
        self.session_execution_view().parameter_settings()
    }
    fn explain_settings(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<
        uqa_core::memory::Produced<uqa_sql::semantics::parameters::explain::ExplainSettings>,
        SQLError,
    > {
        self.session_execution_view().explain_settings(control)
    }
    fn prepared_statements(&self) -> Vec<PreparedStatementMetadata> {
        self.session_execution_view().prepared_statements()
    }
    fn cursors(&self) -> Vec<CursorMetadata> {
        self.session_execution_view().cursors()
    }
}
impl CatalogSession for SessionExecutionView<'_> {
    fn relation_observation(
        &self,
        owner: uqa_core::catalog_identity::CatalogObjectIdentity,
    ) -> Result<Option<uqa_execution::cumulative::RelationObservation>, SQLError> {
        if !self.session.track_counts() {
            return Ok(None);
        }
        self.session
            .cumulative
            .observe_relation(self.cumulative, owner)
            .map(Some)
    }

    fn active_tuples(&self, oid: u32) -> uqa_execution::cumulative::relations::TupleCounts {
        self.session.active_tuples(oid)
    }

    fn replication_store(
        &self,
    ) -> Result<
        (
            uqa_execution::catalog::replication_origins::progress::Store<'_>,
            &uqa_core::CancellationToken,
        ),
        SQLError,
    > {
        Ok((self.origin_store, self.cancellation))
    }

    fn statistics(&self) -> Option<uqa_execution::cumulative::StatisticsView<'_>> {
        Some(
            self.session
                .statistics_view(self.cumulative)
                .with_checkpoints(self.checkpoints),
        )
    }

    fn configuration_records(
        &self,
        view: uqa_sql::catalog::server_configuration::ConfigurationView,
    ) -> uqa_sql::catalog::server_configuration::ConfigurationRecords {
        let roles = std::cell::LazyCell::new(|| self.durable.roles.read());
        self.configuration
            .read()
            .rows(view, |name| roles.contains_key(name))
    }

    fn backend_memory_contexts(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_execution::catalog::backend_memory::BackendMemorySnapshot>, SQLError>
    {
        self.session.backend_memory_contexts(control).map(Some)
    }
    fn backend_session_id(&self) -> Option<u64> {
        Some(self.session_id)
    }
    fn current_role(&self) -> RoleReference {
        SessionExecutionView::current_role(self)
    }
    fn temporary_schema_name(&self) -> String {
        SessionExecutionView::temporary_schema_name(self)
    }
    fn relation_name_resolution(&self) -> RelationNameResolution {
        SessionExecutionView::relation_name_resolution(self)
    }

    fn relation_name_resolution_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<RelationNameResolution>, SQLError> {
        SessionExecutionView::relation_name_resolution_with_control(self, control)
    }

    fn show_parameter(&self, name: &str) -> Result<(String, String), SQLError> {
        SessionExecutionView::show_parameter(self, name)
    }
    fn parameter_name_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<String>, SQLError> {
        SessionExecutionView::parameter_name_with_control(self, name, control)
    }
    fn parameter_settings(&self) -> Vec<uqa_sql::semantics::parameters::setting::ParameterSetting> {
        SessionExecutionView::parameter_settings(self)
    }
    fn explain_settings(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<
        uqa_core::memory::Produced<uqa_sql::semantics::parameters::explain::ExplainSettings>,
        SQLError,
    > {
        SessionExecutionView::explain_settings(self, control)
    }
    fn prepared_statements(&self) -> Vec<PreparedStatementMetadata> {
        SessionExecutionView::prepared_statements(self)
    }
    fn cursors(&self) -> Vec<CursorMetadata> {
        SessionExecutionView::cursors(self)
    }
}
impl RelationCounts for Engine {
    fn table_doc_count(&self, name: &str) -> Result<u64, SQLError> {
        Engine::table_doc_count(self, name)
    }

    fn heap_estimate(
        &self,
        table: &str,
    ) -> Result<uqa_execution::catalog::services::RelationEstimate, SQLError> {
        let sample = self.measured_relation_size(table)?.unwrap_or_default();
        Ok(uqa_execution::catalog::services::RelationEstimate {
            tuples: sample.relation_rows().map_or(-1.0, |n| n as f64),
            pages: sample.relation_pages().unwrap_or_default(),
            visible_pages: sample.visible_pages(),
        })
    }

    fn table_column_statistics(
        &self,
        name: &str,
    ) -> Result<Vec<uqa_execution::catalog::services::CatalogColumnStatistic>, SQLError> {
        Engine::table_column_statistics(self, name)
    }

    fn index_estimate(
        &self,
        table: &str,
        identity: &[u8; 16],
        layout: Option<uqa_execution::catalog::services::BTreeLayout<'_>>,
    ) -> Result<Option<uqa_execution::catalog::services::RelationEstimate>, SQLError> {
        let sample =
            self.read_index_statistics(table, identity, |index| (index.rows, index.btree))?;
        sample
            .map(|(rows, btree)| {
                let pages = match (layout, btree) {
                    (None, _) => 0,
                    (Some(_), Some(size)) => size.pages,
                    (Some(tree), None) => uqa_planner::cardinality::btree_pages(
                        rows,
                        tree.attributes,
                        tree.keys,
                        tree.fill,
                    )?,
                };
                Ok(uqa_execution::catalog::services::RelationEstimate {
                    tuples: rows as f64,
                    pages,
                    visible_pages: 0,
                })
            })
            .transpose()
    }

    fn index_column_statistics(
        &self,
        table: &str,
        identity: &[u8; 16],
        attribute_names: &[String],
    ) -> Result<Vec<uqa_execution::catalog::services::CatalogColumnStatistic>, SQLError> {
        self.read_index_statistics(table, identity, |index| {
            let mut projected = Vec::with_capacity(index.columns.len());
            if index.columns.is_empty() {
                return Ok(projected);
            }
            for (position, name) in attribute_names.iter().enumerate() {
                let number = uqa_sql::catalog::relation_attributes::consecutive_number(position)?;
                if let Some(stats) = index.attribute(number) {
                    projected.push(Self::project_column_statistics(name, stats, false));
                }
            }
            Ok(projected)
        })?
        .transpose()
        .map(Option::unwrap_or_default)
    }
}
impl CatalogNamespace for Engine {
    fn initialize_temporary_namespace(&self) -> Result<(), SQLError> {
        self.relation_creation_context()
            .initialize_temporary_namespace()
    }
    fn current_schema_names(&self, implicit: bool) -> Result<Vec<String>, SQLError> {
        self.catalog_execution().current_schema_names(implicit)
    }
    fn current_schema_names_with_catalog(
        &self,
        catalog: &uqa_execution::catalog::CatalogReadView,
        implicit: bool,
    ) -> Result<Vec<String>, SQLError> {
        Ok(uqa_execution::catalog::namespaces::current_schema_names(
            catalog,
            &self.session_execution_view().relation_name_resolution(),
            &self.current_role(),
            implicit,
        ))
    }
}

impl uqa_execution::catalog::services::CatalogSnapshotSource for Engine {
    fn bind_query_reads(
        &self,
        snapshot: uqa_execution::catalog::CatalogReadView,
    ) -> Result<uqa_execution::catalog::CatalogReadView, SQLError> {
        let map_error =
            |error| uqa_execution::storage_errors::storage_error("bind catalog reads", &error);
        let Some(context) = self.graph_read_context().map_err(map_error)? else {
            return Ok(snapshot);
        };
        Ok(snapshot.with_graph_reads(
            self.new_graph_store().map_err(map_error)?,
            context,
            &self.runtime.cancellation,
        ))
    }

    fn retain_catalog_rows(
        &self,
        snapshot: uqa_execution::catalog::CatalogReadView,
        pages: uqa_execution::catalog::large_objects::PageSelection<'_>,
    ) -> Result<uqa_execution::catalog::CatalogReadView, SQLError> {
        self.retain_catalog_rows_at(
            snapshot,
            pages,
            self.query_catalog_snapshot
                .as_ref()
                .map(|view| &view.large_object_pages),
        )
    }

    fn refreshed_catalog_snapshot(
        &self,
    ) -> Result<uqa_execution::catalog::CatalogReadView, SQLError> {
        self.refresh_catalog()?;
        Ok(self.catalog_read_view())
    }

    fn refresh_catalog(&self) -> Result<(), SQLError> {
        self.synchronize_table_catalog()
            .map_err(|error| SQLError::Internal(format!("load table catalog: {error}")))?;
        self.synchronize_catalog_registries()
            .map_err(|error| SQLError::Internal(format!("load relation catalog: {error}")))?;
        Ok(())
    }

    fn catalog_snapshot(&self) -> uqa_execution::catalog::CatalogReadView {
        self.catalog_read_view()
    }

    fn builtin_routine_permissions(
        &self,
        current_role: RoleReference,
    ) -> uqa_execution::catalog::security::builtin_routines::execution::BuiltinRoutinePermissions
    {
        use uqa_execution::catalog::security::builtin_routines::execution::BuiltinRoutinePermissions;

        if let Some(snapshot) = &self.query_catalog_snapshot {
            return BuiltinRoutinePermissions::new(snapshot.read_view.clone(), current_role);
        }
        BuiltinRoutinePermissions::from_roles(
            self.durable.role_catalog_snapshot(),
            self.durable.builtin_routine_security.snapshot(),
            current_role,
        )
    }

    fn sql_routines_require_execute_checks(&self, role: &RoleReference) -> bool {
        if let Some(snapshot) = &self.query_catalog_snapshot {
            return snapshot.read_view.sql_routines_require_execute_checks(role);
        }
        if uqa_sql::catalog::roles::memberships::role_is_superuser(
            &self.durable.roles.snapshot(),
            role,
        ) || self.durable.sql_user_functions.read().is_empty()
        {
            return false;
        }
        self.catalog_read_view()
            .sql_routines_require_execute_checks(role)
    }

    fn current_catalog_snapshot(&self) -> uqa_execution::catalog::CatalogReadView {
        self.restored_catalog_read_view()
    }

    fn current_catalog_revision(&self) -> Option<u64> {
        Some(self.runtime.regtype_output_cache.revision())
    }
}

use uqa_core::Value;
impl Engine {
    pub(crate) fn clear_regtype_output_cache(&self) {
        self.runtime.invalidate_catalog_views();
    }
}

use uqa_execution::catalog::services::{
    CatalogExpressionEvaluation, ViewCatalogCapabilities, ViewCatalogMetadata,
};
use uqa_sql::ast::{Expr, TriggerEvent};
impl CatalogExpressionEvaluation for Engine {
    fn evaluate(&self, expression: &Expr) -> Result<Value, SQLError> {
        crate::capabilities::query_expressions::eval_lowered_expression(self, expression, None, &[])
    }
}
impl ViewCatalogCapabilities for Engine {
    fn view_updatability_with_catalog(
        &self,
        name: &str,
        catalog: &uqa_execution::catalog::CatalogReadView,
        resolution: &RelationNameResolution,
    ) -> Result<ViewCatalogMetadata, SQLError> {
        let resources = self.query_retention_control()?;
        let control = uqa_core::memory::ProductionControl::new(
            resources.memory(),
            resources.cancellation(),
            self.query_runtime_view().cancellation,
        );
        let retained = uqa_execution::catalog::view::metadata::RetainedViewCatalog {
            catalog,
            resolution,
            fallback: self,
            replica: self.session_replication_role_is_replica(),
            control: control.capture(),
        };
        let metadata = uqa_sql::semantics::view_rewrite::view_updatability(
            uqa_sql::semantics::view_rewrite::context::ViewRewriteContext {
                catalog: &retained,
                ..self.view_rewrite_context()
            },
            name,
        )?;
        Ok(ViewCatalogMetadata {
            catalog: metadata.catalog,
            catalog_columns: metadata.catalog_columns,
            check_option: metadata.check_option,
        })
    }
    fn has_instead_of_trigger_with_catalog(
        &self,
        name: &str,
        event: TriggerEvent,
        catalog: &uqa_execution::catalog::CatalogReadView,
        resolution: &RelationNameResolution,
    ) -> Result<bool, SQLError> {
        let resources = self.query_retention_control()?;
        let control = uqa_core::memory::ProductionControl::new(
            resources.memory(),
            resources.cancellation(),
            self.query_runtime_view().cancellation,
        );
        let retained = uqa_execution::catalog::view::metadata::RetainedViewCatalog {
            catalog,
            resolution,
            fallback: self,
            replica: self.session_replication_role_is_replica(),
            control: control.capture(),
        };
        uqa_sql::semantics::view_rewrite::has_instead_of_trigger(
            uqa_sql::semantics::view_rewrite::context::ViewRewriteContext {
                catalog: &retained,
                ..self.view_rewrite_context()
            },
            name,
            event,
        )
    }
    fn view_updatability(&self, name: &str) -> Result<ViewCatalogMetadata, SQLError> {
        let metadata =
            uqa_sql::semantics::view_rewrite::view_updatability(self.view_rewrite_context(), name)?;
        Ok(ViewCatalogMetadata {
            catalog: metadata.catalog,
            catalog_columns: metadata.catalog_columns,
            check_option: metadata.check_option,
        })
    }
    fn has_instead_of_trigger(&self, name: &str, event: TriggerEvent) -> Result<bool, SQLError> {
        uqa_sql::semantics::view_rewrite::has_instead_of_trigger(
            self.view_rewrite_context(),
            name,
            event,
        )
    }
}

impl Engine {
    pub(crate) fn persistent_catalog_session(
        &self,
    ) -> Option<uqa_storage::PersistentStorageSession> {
        Some(uqa_storage::PersistentStorageSession::new(
            self.storage.catalog.clone()?,
            self.storage.backend.clone()?,
        ))
    }

    pub(crate) fn publish_catalog_constraint_tuples(&self) -> Result<(), SQLError> {
        let (Some(catalog), Some(backend)) = (&self.storage.catalog, &self.storage.backend) else {
            return Ok(());
        };
        if !uqa_execution::catalog::tuples::publication::has_pending(catalog.as_ref()).map_err(
            |error| {
                uqa_execution::storage_errors::storage_error("inspect pending catalog rows", &error)
            },
        )? {
            return Ok(());
        }
        let storage = uqa_storage::PersistentStorageSession::new(catalog.clone(), backend.clone());
        uqa_execution::catalog::tuples::publication::publish_pending(
            &self.catalog_execution(),
            &self.restored_catalog_read_view(),
            &self.session_execution_view().relation_name_resolution(),
            &storage,
        )
    }
}

impl Engine {
    pub(crate) fn initialize_catalog_constraint_tuples(
        &self,
        catalog: &std::sync::Arc<dyn uqa_storage::CatalogFacade>,
        backend: &std::sync::Arc<dyn uqa_storage::PersistentStorageBackend>,
    ) -> uqa_storage::StorageBackendResult<()> {
        if !uqa_execution::catalog::tuples::publication::requires_initialization(catalog.as_ref())?
        {
            return self.publish_catalog_constraint_tuples().map_err(|error| {
                uqa_storage::StorageBackendError::backend("finish restored physical catalog", error)
            });
        }
        uqa_execution::catalog::tuples::publication::initialize(
            &self.catalog_execution(),
            &self.restored_catalog_read_view(),
            &self.session_execution_view().relation_name_resolution(),
            &uqa_storage::PersistentStorageSession::new(catalog.clone(), backend.clone()),
        )
        .map_err(|error| {
            uqa_storage::StorageBackendError::backend("initialize physical catalog", error)
        })
    }
}

impl NamedTupleStorage for Engine {
    fn catalog_record_snapshot(&self) -> CatalogRecordSnapshot {
        let boundary = self
            .session
            .transactions
            .lock()
            .first()
            .and_then(|frame| frame.fixed_catalog_records.clone());
        CatalogRecordSnapshot {
            boundary,
            cancellation: self.runtime.cancellation.clone(),
        }
    }

    fn named_tuple_storage(&self) -> Option<uqa_storage::PersistentStorageSession> {
        self.persistent_catalog_session()
    }
}
