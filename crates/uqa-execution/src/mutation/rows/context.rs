//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Row metadata and scoped expressions used to construct mutation row images.

use crate::{
    catalog::context::CatalogContext, query::relational::QueryExpressionFactory,
    FunctionTypeResolver,
};
use uqa_core::DocId;
use uqa_sql::SQLError;
use uqa_storage::DocumentMetadata;

pub use uqa_sql::semantics::mutation_rows::MutationRowCatalog;

pub trait RowImageCatalog:
    MutationRowCatalog + crate::query::generated::GeneratedColumnCatalog
{
}
impl<T: MutationRowCatalog + crate::query::generated::GeneratedColumnCatalog> RowImageCatalog
    for T
{
}

/// Tuple provenance from the statement's read generation and write transaction.
pub trait MutationTupleMetadata: Sync {
    /// Read the canonically bound storage relation identity without constructing a database-wide catalog for each row image.
    fn table_relation_oid(&self, table: &str) -> Result<i64, SQLError>;
    fn document_metadata(
        &self,
        table: &str,
        doc_id: DocId,
    ) -> Result<Option<DocumentMetadata>, SQLError>;
    fn allocate_tuple_version(&self, storage_table: &str) -> Result<DocumentMetadata, SQLError>;
}

#[derive(Clone, Copy)]
pub struct MutationRowContext<'a> {
    pub catalog: CatalogContext<'a>,
    pub relations: &'a dyn RowImageCatalog,
    pub tuples: &'a dyn MutationTupleMetadata,
}

#[derive(Clone)]
pub struct MutationExpressionContext<'a, S: Clone + 'static> {
    pub types: &'a dyn FunctionTypeResolver,
    pub expressions: &'a dyn QueryExpressionFactory<S>,
}
impl<S: Clone + 'static> Copy for MutationExpressionContext<'_, S> {}
