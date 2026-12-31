//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Consumer-owned services required to project catalog rows.
use super::RelationNameResolution;
use uqa_core::Value;
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::catalog::session::{CursorMetadata, PreparedStatementMetadata};
use uqa_sql::{
    ast::{Expr, TriggerEvent},
    SQLError,
};

pub trait CatalogSession: Sync {
    fn replication_store(
        &self,
    ) -> Result<
        (
            super::replication_origins::progress::Store<'_>,
            &uqa_core::CancellationToken,
        ),
        SQLError,
    > {
        Err(SQLError::Internal(
            "replication requires a live session".into(),
        ))
    }

    /// Cumulative counters and the transaction snapshot for a live database backend.
    fn statistics(&self) -> Option<crate::cumulative::StatisticsView<'_>> {
        None
    }

    fn relation_observation(
        &self,
        _owner: uqa_core::catalog_identity::CatalogObjectIdentity,
    ) -> Result<Option<crate::cumulative::RelationObservation>, SQLError> {
        Ok(None)
    }

    fn sequence_position_read(
        &self,
        owner: uqa_core::catalog_identity::CatalogObjectIdentity,
    ) -> Result<(), SQLError> {
        if let Some(activity) = self.relation_observation(owner)? {
            activity.shared_position();
        }
        Ok(())
    }

    fn active_tuples(&self, _oid: u32) -> crate::cumulative::relations::TupleCounts {
        crate::cumulative::relations::TupleCounts::default()
    }

    /// Retain the invoking query's allowance and cancellation while a live catalog scans native resources.
    fn catalog_row_resources(&self) -> Result<uqa_core::memory::OwnedProductionControl, SQLError> {
        self.check_interrupt()?;
        Ok(uqa_core::memory::ProductionControl::uncontrolled().capture())
    }
    fn check_interrupt(&self) -> Result<(), uqa_core::QueryCancelled> {
        Ok(())
    }
    /// The session registered with the database lock manager. A catalog-only reader has no transaction.
    fn backend_session_id(&self) -> Option<u64> {
        None
    }
    fn current_role(&self) -> RoleReference;
    fn temporary_schema_name(&self) -> String;
    fn relation_name_resolution(&self) -> RelationNameResolution;
    /// Native sessions admit copies directly from locked session state; external services may supply their existing owned snapshot.
    fn relation_name_resolution_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<RelationNameResolution>, SQLError> {
        self.relation_name_resolution().copy_with_control(control)
    }
    /// The canonical name of the parameter `name` refers to and its value as `SHOW` reports it.
    fn show_parameter(&self, name: &str) -> Result<(String, String), SQLError>;
    /// Describe a SHOW column without constructing its current setting. External services preserve their existing resolution callback.
    fn parameter_name_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<String>, SQLError> {
        control.check()?;
        let (name, _) = self.show_parameter(name)?;
        Ok(control.copy_text(&name)?)
    }

    /// Every parameter that `SHOW ALL` and `pg_settings` report, in name order.
    fn parameter_settings(&self) -> Vec<uqa_sql::semantics::parameters::setting::ParameterSetting>;
    /// Native sessions override this boundary to read only selected planning parameters. An external implementation may supply its existing settings snapshot.
    fn explain_settings(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<
        uqa_core::memory::Produced<uqa_sql::semantics::parameters::explain::ExplainSettings>,
        SQLError,
    > {
        let settings = self.parameter_settings();
        uqa_sql::semantics::parameters::explain::capture(
            &|definition, control| {
                settings
                    .iter()
                    .find(|setting| setting.definition.name == definition.name)
                    .map(|setting| control.copy_text(&setting.setting).map_err(Into::into))
                    .transpose()
            },
            control,
        )
    }
    fn prepared_statements(&self) -> Vec<PreparedStatementMetadata>;
    fn cursors(&self) -> Vec<CursorMetadata>;
    /// A reader with no attached backend owns no private memory contexts.
    fn configuration_records(
        &self,
        view: uqa_sql::catalog::server_configuration::ConfigurationView,
    ) -> uqa_sql::catalog::server_configuration::ConfigurationRecords {
        uqa_sql::catalog::server_configuration::ServerConfiguration::default().rows(view, |_| false)
    }

    fn backend_memory_contexts(
        &self,
        _control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<super::backend_memory::BackendMemorySnapshot>, SQLError> {
        Ok(None)
    }
}
pub trait CatalogExpressionEvaluation: Sync {
    fn evaluate(&self, expression: &Expr) -> Result<Value, SQLError>;
}
/// Per-column distribution summary adapted from table statistics without planner dependencies.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogColumnStatistic {
    pub column_name: String,
    pub row_count: u64,
    pub null_count: u64,
    pub distinct_count: u64,
    pub avg_width: Option<i32>,
    pub inherited: bool,
    pub pg_stadistinct: Option<f32>,
    pub correlation: Option<f32>,
    pub min_value: Option<Value>,
    pub max_value: Option<Value>,
    pub histogram: Vec<Value>,
    pub mcv_values: Vec<Value>,
    pub mcv_frequencies: Vec<f64>,
}

/// Planner estimates reported together in one `pg_class` row. A relation without its own storage has no heap pages.
#[derive(Clone, Copy)]
pub struct RelationEstimate {
    pub tuples: f64,
    pub pages: u32,
    pub visible_pages: u32,
}

impl From<f64> for RelationEstimate {
    fn from(tuples: f64) -> Self {
        Self {
            tuples,
            pages: 0,
            visible_pages: 0,
        }
    }
}

pub struct BTreeLayout<'a> {
    pub fill: uqa_sql::schema::indexes::options::BTreeFillFactor,
    pub attributes: &'a [uqa_sql::ast::ColumnDef],
    pub keys: usize,
}

pub trait RelationCounts: Sync {
    fn table_doc_count(&self, table: &str) -> Result<u64, SQLError>;

    fn heap_estimate(&self, table: &str) -> Result<RelationEstimate, SQLError> {
        Ok(RelationEstimate::from(self.table_doc_count(table)? as f64))
    }

    fn table_column_statistics(
        &self,
        _table: &str,
    ) -> Result<Vec<CatalogColumnStatistic>, SQLError> {
        Ok(Vec::new())
    }

    fn index_estimate(
        &self,
        _table: &str,
        _identity: &[u8; 16],
        _layout: Option<BTreeLayout<'_>>,
    ) -> Result<Option<RelationEstimate>, SQLError> {
        Ok(None)
    }

    fn index_column_statistics(
        &self,
        _table: &str,
        _identity: &[u8; 16],
        _attribute_names: &[String],
    ) -> Result<Vec<CatalogColumnStatistic>, SQLError> {
        Ok(Vec::new())
    }
}
pub use uqa_sql::catalog::view::ViewMutationCapabilities;
pub struct ViewCatalogMetadata {
    pub catalog: ViewMutationCapabilities,
    pub catalog_columns: Vec<bool>,
    pub check_option: String,
}
pub trait ViewCatalogCapabilities: Sync {
    fn view_updatability(&self, name: &str) -> Result<ViewCatalogMetadata, SQLError>;
    fn has_instead_of_trigger(&self, name: &str, event: TriggerEvent) -> Result<bool, SQLError>;
    fn view_updatability_with_catalog(
        &self,
        name: &str,
        _catalog: &super::CatalogReadView,
        _resolution: &RelationNameResolution,
    ) -> Result<ViewCatalogMetadata, SQLError> {
        self.view_updatability(name)
    }
    fn has_instead_of_trigger_with_catalog(
        &self,
        name: &str,
        event: TriggerEvent,
        _catalog: &super::CatalogReadView,
        _resolution: &RelationNameResolution,
    ) -> Result<bool, SQLError> {
        self.has_instead_of_trigger(name, event)
    }
}

pub trait CatalogNamespace: Sync {
    /// Resolve an explicit, pending `pg_temp` through the session's namespace owner.
    fn initialize_temporary_namespace(&self) -> Result<(), SQLError>;
    fn current_schema_names(&self, include_implicit: bool) -> Result<Vec<String>, SQLError>;
    /// Resolve visibility through a caller-selected catalog while preserving legacy namespace services.
    fn current_schema_names_with_catalog(
        &self,
        _catalog: &super::CatalogReadView,
        include_implicit: bool,
    ) -> Result<Vec<String>, SQLError> {
        self.current_schema_names(include_implicit)
    }
}

pub trait CatalogSnapshotSource: Sync {
    fn catalog_snapshot(&self) -> super::CatalogReadView;
    /// Capture builtin authority at the same boundary as ordinary catalog reads. Sources may use immutable authority inputs when they prove the existing unrestricted rule without table metadata.
    fn builtin_routine_permissions(
        &self,
        current_role: RoleReference,
    ) -> super::security::builtin_routines::execution::BuiltinRoutinePermissions {
        super::security::builtin_routines::execution::BuiltinRoutinePermissions::new(
            self.catalog_snapshot(),
            current_role,
        )
    }
    fn sql_routines_require_execute_checks(&self, role: &RoleReference) -> bool {
        self.catalog_snapshot()
            .sql_routines_require_execute_checks(role)
    }
    fn refreshed_catalog_snapshot(&self) -> Result<super::CatalogReadView, SQLError>;
    /// Refresh definitions without capturing a query view that definition coordination will discard.
    fn refresh_catalog(&self) -> Result<(), SQLError> {
        self.refreshed_catalog_snapshot().map(|_| ())
    }
    /// Attach the original query participant without replacing the retained catalog or observing unused sources.
    fn bind_query_reads(
        &self,
        snapshot: super::CatalogReadView,
    ) -> Result<super::CatalogReadView, SQLError> {
        Ok(snapshot)
    }
    /// Retain direct catalog rows independently of name binding and SSI attribution.
    fn retain_catalog_rows(
        &self,
        snapshot: super::CatalogReadView,
        _pages: super::large_objects::PageSelection<'_>,
    ) -> Result<super::CatalogReadView, SQLError> {
        Ok(snapshot)
    }
    /// Definition coordination uses the refreshed session catalog, independently from an ordinary query's retained snapshot.
    fn current_catalog_snapshot(&self) -> super::CatalogReadView;
    /// A session-local revision covering all visible definition changes, including private DDL, rollback and refresh after a catalog lock wait. Sources without this guarantee must return `None`.
    fn current_catalog_revision(&self) -> Option<u64> {
        None
    }
}
impl CatalogSnapshotSource for super::CatalogReadView {
    fn current_catalog_revision(&self) -> Option<u64> {
        Some(0)
    }
    fn refresh_catalog(&self) -> Result<(), SQLError> {
        Ok(())
    }
    fn current_catalog_snapshot(&self) -> super::CatalogReadView {
        self.clone()
    }
    fn refreshed_catalog_snapshot(&self) -> Result<super::CatalogReadView, SQLError> {
        Ok(self.clone())
    }
    fn catalog_snapshot(&self) -> super::CatalogReadView {
        self.clone()
    }
}
