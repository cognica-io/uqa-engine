//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluate index expressions on the same local heap sample used for table statistics.

use super::{
    sample::AnalyzeSample,
    values::{AnalyzeObservations, ValueCollector},
};
use crate::mutation::constraints::index_keys::{
    index_key_values, index_predicate_accepts, IndexExpressionContext,
};
use uqa_core::Value;
use uqa_sql::{
    ast::{ColumnType, IndexKey},
    catalog::index::IndexDefinition,
    schema::dependencies::schema_expr_references_column,
    SQLError,
};
use uqa_storage::{document_store::Document, read_control::StorageReadControl};

pub struct AnalyzeIndex<'a> {
    pub(crate) table: &'a str,
    pub(crate) keys: &'a [IndexKey],
    pub(crate) btree_fill: Option<uqa_sql::schema::indexes::options::BTreeFillFactor>,
    pub(crate) definition: &'a IndexDefinition,
}

pub enum IndexObservations {
    AllRows,
    MatchingRows(u64),
    Expressions {
        attributes: Vec<i16>,
        types: Vec<Option<ColumnType>>,
        observed: Box<AnalyzeObservations>,
    },
}

/// An index keeps its catalog identity across REINDEX. The original file
/// uses the index OID and each replacement carries its own file number.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct IndexStorageIdentity {
    object: [u8; 16],
    file: Option<std::num::NonZeroU32>,
}

impl AnalyzeIndex<'_> {
    pub fn storage_identity(&self) -> IndexStorageIdentity {
        IndexStorageIdentity {
            object: self.identity(),
            file: self.definition.file_node,
        }
    }

    fn binding(&self) -> &uqa_sql::catalog::index::IndexCatalogIdentity {
        self.definition
            .catalog
            .as_ref()
            .expect("prepared physical index identity")
    }

    /// An unfiltered, single column B-tree has the heap's version population.
    pub fn heap_key<'a>(
        &self,
        columns: &'a [uqa_sql::ast::ColumnDef],
    ) -> Option<(
        &'a uqa_sql::ast::ColumnDef,
        uqa_sql::schema::indexes::options::BTreeFillFactor,
    )> {
        let [key] = self.keys else { return None };
        if self.definition.predicate.is_some() || !self.definition.included_columns.is_empty() {
            return None;
        }
        let fill = self.btree_fill?;
        let name = key.column()?;
        columns
            .iter()
            .find(|column| column.name == name)
            .map(|column| (column, fill))
    }

    pub fn identity(&self) -> [u8; 16] {
        self.binding().identity.object_id
    }

    /// A stored partial index can count its entries without evaluating its predicate again.
    pub fn partial_key(&self) -> Option<&str> {
        self.definition
            .predicate
            .as_ref()
            .map(|_| self.binding().physical_key.as_str())
    }

    /// Count a partial index from its predicate when its access method has no stored tuple key.
    pub fn matching_rows(
        &self,
        sample: AnalyzeSample<'_>,
        expressions: IndexExpressionContext<'_>,
        reads: &StorageReadControl,
    ) -> Result<u64, SQLError> {
        let mut accepted = 0u64;
        self.visit_matching(sample, expressions, reads, false, |_| {
            accepted = accepted
                .checked_add(1)
                .ok_or_else(|| SQLError::Internal("index row count exceeds bigint".into()))?;
            Ok(())
        })?;
        Ok(accepted)
    }

    fn visit_matching(
        &self,
        sample: AnalyzeSample<'_>,
        expressions: IndexExpressionContext<'_>,
        reads: &StorageReadControl,
        include_keys: bool,
        mut visit: impl FnMut(&Document) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let predicate = self.definition.predicate.as_deref();
        sample.visit_rows(
            self.table,
            expressions,
            reads,
            |name| {
                predicate.is_some_and(|expr| schema_expr_references_column(expr, name))
                    || include_keys
                        && self.keys.iter().any(|key| match key {
                            IndexKey::Column(_) => false,
                            IndexKey::Expression(expr) => schema_expr_references_column(expr, name),
                        })
            },
            |document| {
                if index_predicate_accepts(expressions, self.table, predicate, document)? {
                    visit(document)?;
                }
                Ok(())
            },
        )
    }

    /// Plain, unconditional indexes cover the entire sample without evaluating a row.
    pub fn collect(
        &self,
        sample: AnalyzeSample<'_>,
        expressions: IndexExpressionContext<'_>,
        reads: &StorageReadControl,
        workspace: usize,
        collect_expressions: bool,
        accepts: impl Fn(&Value) -> bool,
    ) -> Result<IndexObservations, SQLError> {
        let mut attributes = Vec::new();
        let mut types = Vec::new();
        for (position, _) in self
            .keys
            .iter()
            .enumerate()
            .filter(|(_, key)| collect_expressions && key.column().is_none())
        {
            let ty = self.definition.key_types.get(position).ok_or_else(|| {
                SQLError::Internal("missing expression index attribute type".into())
            })?;
            attributes.push(uqa_sql::catalog::relation_attributes::consecutive_number(
                position,
            )?);
            types.push(Some(ty.clone()));
        }
        let predicate = self.definition.predicate.as_deref();
        if attributes.is_empty() {
            return if predicate.is_some() {
                self.matching_rows(sample, expressions, reads)
                    .map(IndexObservations::MatchingRows)
            } else {
                Ok(IndexObservations::AllRows)
            };
        }
        let mut values = ValueCollector::new(
            attributes.len(),
            &types,
            workspace,
            expressions.control,
            accepts,
        )?;
        self.visit_matching(sample, expressions, reads, true, |document| {
            let keys = index_key_values(expressions, self.table, self.keys, document)?;
            values.record_row(
                self.keys
                    .iter()
                    .zip(keys)
                    .filter_map(|(key, value)| key.column().is_none().then_some(value)),
            )
        })?;
        let observed = values.finish(workspace, reads.cancellation())?;
        Ok(IndexObservations::Expressions {
            attributes,
            types,
            observed: Box::new(observed),
        })
    }
}
