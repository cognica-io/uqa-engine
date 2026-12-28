//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Services for row validation, key reservations, and referenced-row checks.
use crate::query::document_changes::DocumentChanges;
use crate::row_locks::{session::RowLockSession, LockAcquire};
use uqa_core::{DocId, PostingList, Predicate, Value};
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::{
    ast::ForeignKey,
    semantics::{partition::PartitionContext, referential::ReferentialCatalog},
    SQLError,
};
use uqa_storage::{document_store::Document, ValueIndexKey};

pub use uqa_sql::semantics::constraint_catalog::ConstraintCatalog;

pub trait RowConstraintCatalog:
    ConstraintCatalog + crate::query::generated::GeneratedColumnCatalog
{
}
impl<T: ConstraintCatalog + crate::query::generated::GeneratedColumnCatalog> RowConstraintCatalog
    for T
{
}

/// Mutation-visible row images and the identities changed by an active command overlay.
pub trait MutationRead {
    fn table_doc_ids(&self, table: &str) -> Result<Vec<DocId>, SQLError>;
    fn table_doc_id_page(
        &self,
        table: &str,
        after: Option<DocId>,
        limit: usize,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> Result<uqa_core::memory::BudgetedVec<DocId>, SQLError>;
    fn live_table_doc_ids(&self, table: &str) -> Result<Vec<DocId>, SQLError>;
    /// A physical source lends version metadata while candidate identities
    /// are captured. Identity-only inputs already publish their scan order.
    fn live_heap_source(
        &self,
        _table: &str,
    ) -> Result<Option<std::sync::Arc<dyn crate::query::table_read::TableRead>>, SQLError> {
        Ok(None)
    }
    fn live_table_doc_id_page(
        &self,
        table: &str,
        after: Option<DocId>,
        limit: usize,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> Result<uqa_core::memory::BudgetedVec<DocId>, SQLError>;
    fn get_document(&self, table: &str, doc_id: DocId) -> Result<Option<Document>, SQLError>;
    /// Read the stored fields without materializing expressions from the current descriptor; a retained rewrite supplies its original descriptor.
    fn raw_document(&self, table: &str, doc_id: DocId) -> Result<Option<Document>, SQLError>;
    /// The changes of `table` that the active command overlays and this transaction's fixed-snapshot reads hold above its storage view, without copying them.
    fn command_overlay_changes(
        &self,
        table: &str,
    ) -> Result<Option<crate::query::document_changes::DocumentChanges>, SQLError>;
}
pub trait MutationIndexRead {
    /// Pin the exact evaluated tuples with their command overlay. The returned
    /// handle holds no relation, transaction or provider guard.
    fn comparison_input(
        &self,
        table: &str,
        index: &uqa_sql::catalog::index::IndexCatalogIdentity,
    ) -> Result<crate::catalog::index::value::ComparisonInput, SQLError>;
    /// Retain the statement's allowance while comparing and encoding index keys.
    fn index_key_control(&self) -> Result<uqa_core::memory::OwnedProductionControl, SQLError> {
        Ok(uqa_core::memory::ProductionControl::uncontrolled().capture())
    }
    fn index_definitions(
        &self,
    ) -> Result<std::sync::Arc<crate::catalog::index::physical::PhysicalIndexDefinitions>, SQLError>;
    fn find_conflict(
        &self,
        table: &str,
        columns: &[String],
        values: &[Value],
    ) -> Result<Option<DocId>, SQLError>;
    /// The visible rows the active commands staged for `table` whose `columns` hold `values`, a missing column holding null.
    fn staged_matches(
        &self,
        table: &str,
        columns: &[String],
        values: &[Value],
    ) -> Result<Vec<DocId>, SQLError>;
    fn visit_staged_matches(
        &self,
        table: &str,
        columns: &[String],
        values: &[Value],
        visit: &mut dyn FnMut(DocId) -> Result<(), SQLError>,
    ) -> Result<(), SQLError>;
    /// Probe already evaluated physical tuple keys and retain only the command rows that mask the mutation-visible stored index.
    fn staged_expression_matches(
        &self,
        table: &str,
        physical_key: &str,
        values: &[Value],
    ) -> Result<crate::mutation::overlay::CommandIndexProbe, SQLError>;
    fn visit_staged_expression_matches(
        &self,
        table: &str,
        physical_key: &str,
        values: &[Value],
        visit: &mut dyn FnMut(DocId) -> Result<(), SQLError>,
    ) -> Result<DocumentChanges, SQLError>;
    /// Visit distinct candidate identities in increasing order without reading documents inside the index borrow. A declined probe invokes no callback.
    fn visit_value_index_key(
        &self,
        table: &str,
        key: &ValueIndexKey,
        predicate: &Predicate,
        visit: &mut dyn FnMut(DocId) -> Result<(), SQLError>,
    ) -> Result<bool, SQLError>;
    fn value_index_scan_key(
        &self,
        table: &str,
        key: &ValueIndexKey,
        predicate: &Predicate,
    ) -> Result<Option<PostingList>, SQLError>;
    /// Capture ordered identities without loading documents inside the retained index read.
    fn visit_value_index_equal(
        &self,
        table: &str,
        key: &ValueIndexKey,
        value: &Value,
        visit: &mut dyn FnMut(DocId) -> Result<(), SQLError>,
    ) -> Result<bool, SQLError>;
}
pub trait ConstraintTransactions {
    fn reservation_manager(&self) -> &crate::row_locks::RowLockManager;
    fn defer_key_recheck(
        &self,
        identity: uqa_sql::catalog::constraints::ConstraintIdentity,
        row: crate::row_locks::RowLockKey,
        timing: uqa_sql::ast::ConstraintDeferrability,
    ) -> Result<bool, SQLError>;
    fn foreign_key_is_deferred(&self, table: &str, key: &ForeignKey) -> Result<bool, SQLError>;
    /// Whether the checks that a change to a referenced row fires are deferred, under the constraint `derived` names when the foreign key derives one on the firing partition.
    fn referenced_key_is_deferred(
        &self,
        table: &str,
        key: &ForeignKey,
        derived: Option<&uqa_sql::ast::ReferencedPartitionConstraint>,
    ) -> Result<bool, SQLError>;
    fn refresh_explicit_statement_snapshot(&self) -> Result<(), SQLError>;
    fn lock_key_reservation(&self, key: [u8; 32], table: &str) -> Result<LockAcquire, SQLError>;
    /// All keys are evaluated before this boundary, with no reads or callbacks between reservations.
    fn lock_key_reservations(
        &self,
        keys: &[[u8; 32]],
        table: &str,
    ) -> Result<Vec<LockAcquire>, SQLError> {
        keys.iter()
            .map(|key| self.lock_key_reservation(*key, table))
            .collect()
    }
}
pub trait MutationNamespace {
    fn current_role(&self) -> RoleReference;
    fn require_schema_privilege(
        &self,
        schema: &str,
        role: &RoleReference,
        privilege: crate::catalog::security::schema::SchemaACLPrivilege,
    ) -> Result<(), SQLError>;
}
#[derive(Clone, Copy)]
pub struct ConstraintContext<'a> {
    pub catalog: &'a dyn RowConstraintCatalog,
    pub values: &'a (dyn uqa_sql::expr::SQLValueCatalog + Send + Sync),
    pub reads: &'a dyn MutationRead,
    pub indexes: &'a dyn MutationIndexRead,
    pub transactions: &'a dyn ConstraintTransactions,
    pub locks: &'a dyn RowLockSession,
    pub namespace: &'a dyn MutationNamespace,
    pub referrers: &'a dyn ReferentialCatalog,
    pub partitions: PartitionContext<'a>,
    pub diagnostics: &'a dyn ConstraintDiagnosticSource,
    /// The memory a constraint's validation may sort keys in before it spills.
    pub memory: &'a dyn crate::query::runtime::QueryMemorySettings,
    pub cancellation: &'a uqa_core::CancellationToken,
}

/// Capture catalog output and authority only after a key conflict has been found.
pub trait ConstraintDiagnosticSource {
    fn diagnostic_context(&self) -> ConstraintDiagnosticContext<'_>;
}

#[derive(Clone, Copy)]
pub struct ConstraintDiagnosticContext<'a> {
    pub catalog: crate::catalog::context::CatalogContext<'a>,
    pub authorization: crate::catalog::security::table_authorization::TableAuthorizationContext<'a>,
}
