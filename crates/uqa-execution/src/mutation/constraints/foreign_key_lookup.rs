//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Referenced-key lookups use the column equality that the foreign key declares.

use super::{
    authorize_foreign_key_parent_namespace, foreign_key_scan_tables, ConstraintContext,
    EnforcedKeyExecution, ForeignKey, ForeignKeyComparison, ForeignKeyLookup,
    PhysicalDocumentIdentity, SQLError, Value,
};
use uqa_sql::catalog::collations::KeyCollations;

pub fn find_foreign_key_parent(
    context: ConstraintContext<'_>,
    fk: &ForeignKey,
    lookup: &ForeignKeyLookup,
) -> Result<Option<PhysicalDocumentIdentity>, SQLError> {
    authorize_foreign_key_parent_namespace(context, fk)?;
    let key = ParentKey {
        fk,
        collations: &lookup.comparison.equality_collations,
        values: &lookup.values,
    };
    key.find(
        context,
        (!lookup.comparison.exact_reference_lookup).then_some(&lookup.comparison),
    )
}

pub(crate) fn find_exact_foreign_key_parent(
    context: ConstraintContext<'_>,
    fk: &ForeignKey,
    collations: &KeyCollations,
    values: &[Value],
) -> Result<Option<PhysicalDocumentIdentity>, SQLError> {
    ParentKey {
        fk,
        collations,
        values,
    }
    .find(context, None)
}

struct ParentKey<'a> {
    fk: &'a ForeignKey,
    collations: &'a KeyCollations,
    values: &'a [Value],
}

impl ParentKey<'_> {
    fn find(
        &self,
        context: ConstraintContext<'_>,
        coercion: Option<&ForeignKeyComparison>,
    ) -> Result<Option<PhysicalDocumentIdentity>, SQLError> {
        for table in foreign_key_scan_tables(context.partitions.catalog, &self.fk.ref_table)? {
            let found = if let Some(coercion) = coercion {
                self.scan(context, &table, Some(coercion))?
            } else if self.collations.is_empty() {
                context
                    .indexes
                    .find_conflict(&table, &self.fk.ref_columns, self.values)?
            } else {
                self.probe_collated_key(context, &table)?
            };
            if let Some(doc_id) = found {
                return Ok(Some(PhysicalDocumentIdentity { table, doc_id }));
            }
        }
        Ok(None)
    }

    /// An index can override the column collation, and REFERENCES can list the same columns in another order. Only matching attribute equalities can answer the reference probe.
    fn probe_collated_key(
        &self,
        context: ConstraintContext<'_>,
        table: &str,
    ) -> Result<Option<uqa_core::DocId>, SQLError> {
        for index in context
            .catalog
            .enforced_keys(table)
            .map_err(SQLError::Internal)?
        {
            if index.predicate.is_some() || index.keys.len() != self.values.len() {
                continue;
            }
            let positions = index
                .keys
                .iter()
                .enumerate()
                .map(|(position, key)| {
                    let column = key.column()?;
                    let source = self.fk.ref_columns.iter().position(|name| name == column)?;
                    (index.equality_collations.get(position) == self.collations.get(source))
                        .then_some(source)
                })
                .collect::<Option<Vec<_>>>();
            let Some(positions) = positions else {
                continue;
            };
            if positions.iter().copied().eq(0..self.values.len()) {
                return index.find_conflict(context, table, self.values, None);
            }
            // A unique index repeating an attribute cannot identify this tuple.
            if positions
                .iter()
                .enumerate()
                .any(|(i, p)| positions[..i].contains(p))
            {
                continue;
            }
            let values = positions
                .into_iter()
                .map(|p| self.values[p].clone())
                .collect::<Vec<_>>();
            return index.find_conflict(context, table, &values, None);
        }
        self.scan(context, table, None)
    }

    fn scan(
        &self,
        context: ConstraintContext<'_>,
        table: &str,
        coercion: Option<&ForeignKeyComparison>,
    ) -> Result<Option<uqa_core::DocId>, SQLError> {
        let ids = crate::mutation::candidate_ids::CandidateIds::from_pages(
            context.memory.work_mem_bytes()?,
            context.cancellation,
            |after, limit, control| {
                context
                    .reads
                    .table_doc_id_page(table, after, limit, control)
            },
        )?;
        let production = context.indexes.index_key_control()?;
        for row in ids.read_rows()? {
            let (_, id) = row?;
            let Some(document) = context.reads.get_document(table, id)? else {
                continue;
            };
            let actual = self
                .fk
                .ref_columns
                .iter()
                .map(|column| document.get(column).cloned().unwrap_or(Value::Null))
                .collect();
            let actual = match coercion {
                Some(comparison) => comparison.normalize_referenced(actual)?,
                None => actual,
            };
            if self.collations.values_equal(
                &actual,
                self.values,
                context.values,
                &production.control(),
            )? {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }
}
