//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retained relation state, physical publication and session boundaries used by VACUUM.
use crate::mutation::publication::DocumentVectors;
use std::ops::{Deref, DerefMut};
use uqa_core::DocId;
use uqa_sql::{
    ast::RelationPersistence,
    maintenance::{MaintenanceRequest, VacuumOptions},
    SQLError,
};
use uqa_storage::{document_store::Document, DocumentStore, StorageBackendResult, StoredDocument};
/// Saved statistics for the retained relation; maintenance chooses when to restore and persist them.
pub trait VacuumStatistics {
    fn loaded(&self) -> bool;
    fn dirty(&self) -> bool;
    fn restore(&self);
    fn persist(&self, table: &str) -> StorageBackendResult<()>;
}
pub type VacuumDocuments<'a> =
    Box<dyn Deref<Target = uqa_storage::StorageHandle<dyn DocumentStore>> + 'a>;
pub type VacuumVectorIndexes<'a> =
    Box<dyn DerefMut<Target = uqa_storage::vector_index::VectorIndexes> + 'a>;
pub trait VacuumTable {
    fn statistics(&self) -> Box<dyn VacuumStatistics + '_>;
    fn documents(&self) -> VacuumDocuments<'_>;
    fn document_vectors(&self, document: &Document) -> Result<DocumentVectors, SQLError>;
    fn replace_heap(&self, name: &str) -> StorageBackendResult<()>;
    fn clear_text_index(&self) -> StorageBackendResult<()>;
    fn vector_indexes(&self) -> VacuumVectorIndexes<'_>;
    fn clear_value_indexes(&self) -> StorageBackendResult<()>;
    fn persistence(&self) -> RelationPersistence;
    fn restore_document(
        &self,
        name: &str,
        id: DocId,
        document: StoredDocument,
        vectors: DocumentVectors,
    ) -> Result<(), SQLError>;
    fn rebuild_indexes(
        &self,
        name: &str,
        rebuilt: &mut dyn FnMut() -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()>;
    fn publish_rewrite(&self, name: &str, rows: u64) -> StorageBackendResult<()>;
}
pub trait VacuumRelations {
    fn require_table(&self, name: &str) -> Result<Box<dyn VacuumTable + '_>, SQLError>;
}
pub trait VacuumStorage {
    fn reclaim_obsolete(&self) -> StorageBackendResult<()>;
    fn finish_reclamation(
        &self,
        _scope: uqa_storage::StorageReclamation,
    ) -> StorageBackendResult<()> {
        self.reclaim_obsolete()
    }
    fn vacuum(&self) -> StorageBackendResult<()>;
    fn clear_btree_indexes(&self, table: &str) -> StorageBackendResult<()>;
}
pub trait RelationMaintenance {
    fn reindex_target(
        &self,
        statement: &uqa_sql::ast::ReindexStmt,
        selected: Option<super::reindex::Selection>,
    ) -> StorageBackendResult<Vec<super::reindex::Selection>>;
    fn cluster_target(
        &self,
        task: super::cluster::Task,
        verbose: bool,
    ) -> StorageBackendResult<Vec<super::cluster::Selection>>;
    fn vacuum_target(
        &self,
        target: &super::analyze::SelectedAnalyzeTarget,
        options: &VacuumOptions,
    ) -> StorageBackendResult<bool>;
    fn select_targets(
        &self,
        name: Option<&str>,
        descendants: bool,
        request: MaintenanceRequest,
    ) -> Result<Vec<super::analyze::SelectedAnalyzeTarget>, SQLError>;
    fn analyze_target(
        &self,
        table: super::analyze::SelectedAnalyzeTarget,
        columns: &[String],
        request: MaintenanceRequest,
    ) -> StorageBackendResult<()>;
}
pub trait VacuumTransactions {
    fn depth(&self) -> usize;
}
pub struct VacuumContext<'a> {
    pub relations: &'a dyn VacuumRelations,
    pub storage: &'a dyn VacuumStorage,
    pub maintenance: &'a dyn RelationMaintenance,
    pub transactions: &'a dyn VacuumTransactions,
}
