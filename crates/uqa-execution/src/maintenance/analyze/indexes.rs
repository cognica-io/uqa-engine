//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluate index expressions on the same local heap sample used for table statistics.

use super::{
    reservoir::ReservoirSample,
    values::{AnalyzeObservations, AnalyzeSource, ValueCollector, ROW_BATCH},
};
use crate::mutation::constraints::index_keys::{
    index_key_values, index_predicate_accepts, IndexExpressionContext,
};
use std::sync::Arc;
use uqa_core::{memory::OwnedMap, DocId, Value};
use uqa_sql::{
    ast::{ColumnType, IndexKey},
    catalog::index::IndexDefinition,
    schema::dependencies::schema_expr_references_column,
    SQLError,
};
use uqa_storage::{
    document_store::{read_selected_field, Document},
    read_control::StorageReadControl,
    DocumentStore, StorageBackendError,
};

pub struct AnalyzeIndex<'a> {
    pub(crate) table: &'a str,
    pub(crate) keys: &'a [IndexKey],
    pub(crate) definition: &'a IndexDefinition,
}

#[derive(Clone, Copy)]
pub enum LocalSample<'a> {
    All(&'a Arc<dyn DocumentStore>),
    Reservoir(&'a ReservoirSample<'a>),
}

impl LocalSample<'_> {
    fn visit(
        self,
        reads: &StorageReadControl,
        mut row: impl FnMut(&dyn DocumentStore, DocId) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        match self {
            Self::All(store) => {
                let source = AnalyzeSource {
                    store: Arc::clone(store),
                    sample: None,
                };
                source.visit_id_batches(
                    ROW_BATCH,
                    reads.cancellation(),
                    reads.production_control(),
                    |ids| {
                        for &id in ids {
                            row(store.as_ref(), id)?;
                        }
                        Ok(())
                    },
                )
            }
            Self::Reservoir(sample) => {
                let store = &sample.stores[0];
                for id in sample.relation_ids(0) {
                    row(store.as_ref(), id)?;
                }
                Ok(())
            }
        }
    }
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

impl AnalyzeIndex<'_> {
    fn binding(&self) -> &uqa_sql::catalog::index::IndexCatalogIdentity {
        self.definition
            .catalog
            .as_ref()
            .expect("prepared physical index identity")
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
        sample: LocalSample<'_>,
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
        sample: LocalSample<'_>,
        expressions: IndexExpressionContext<'_>,
        reads: &StorageReadControl,
        include_keys: bool,
        mut visit: impl FnMut(&Document) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let predicate = self.definition.predicate.as_deref();
        let declared = expressions
            .catalog
            .index_key_columns(self.table, &expressions.control)?
            .ok_or_else(|| SQLError::UnknownTable(self.table.into()))?;
        let fields: Vec<_> = declared
            .iter()
            .map(|column| &column.name)
            .filter(|name| {
                predicate.is_some_and(|expr| schema_expr_references_column(expr, name))
                    || include_keys
                        && self.keys.iter().any(|key| match key {
                            IndexKey::Column(_) => false,
                            IndexKey::Expression(expr) => schema_expr_references_column(expr, name),
                        })
            })
            .collect();
        let mut matching = |document: &Document| -> Result<(), SQLError> {
            if index_predicate_accepts(expressions, self.table, predicate, document)? {
                visit(document)?;
            }
            Ok(())
        };
        sample.visit(reads, |store, id| {
            expressions.control.check()?;
            if declared.is_empty() {
                let page = store
                    .get_stored_many_controlled(&[id], reads)
                    .map_err(storage)?;
                if let Some(row) = &page[0] {
                    matching(row.fields())?;
                }
            } else {
                let mut document = Document::new();
                let mut memory = reads.memory().empty_reservation();
                for &field in &fields {
                    if let Some(value) =
                        read_selected_field(store, id, field, reads).map_err(storage)?
                    {
                        memory.grow(OwnedMap::<String, Value>::entry_bytes())?;
                        memory.grow(field.len())?;
                        let (value, lease) = value.into_parts();
                        memory.absorb(lease);
                        document.insert(field.clone(), value);
                    }
                }
                matching(&document)?;
            }
            Ok(())
        })
    }

    /// Plain, unconditional indexes cover the entire sample without evaluating a row.
    pub fn collect(
        &self,
        sample: LocalSample<'_>,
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

fn storage(error: StorageBackendError) -> SQLError {
    uqa_sql::catalog::errors::storage_error("ANALYZE index sample", &error)
}
