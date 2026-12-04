//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scan referenced temporal keys and prove coverage with bounded range and identity owners.

use super::{
    dml_storage_error, missing_document_error, ConstraintContext, Document, ForeignKey,
    PhysicalDocumentIdentity, SQLError, Value,
};
use crate::mutation::row_membership::PhysicalRowLookup as DeletedRowLookup;
use uqa_sql::{expr::CanonicalRange, semantics::period::period_ranges};

mod parents;
mod ranges;
use parents::ParentIds;
pub(crate) use parents::PeriodParentIds;
use ranges::{ParentRanges, RangeObservation};

struct PeriodParents {
    observation: RangeObservation,
    ids: Option<PeriodParentIds>,
}

/// Compatibility collection for callers that explicitly request owned parent identities. Engine constraint paths use bounded replay or coverage-only observation.
pub fn period_foreign_key_coverage(
    context: ConstraintContext<'_>,
    foreign_key: &ForeignKey,
    local_values: &[Value],
    excluded_parents: &[PhysicalDocumentIdentity],
    replacement_parent: Option<(&PhysicalDocumentIdentity, &Document)>,
) -> Result<(bool, Vec<PhysicalDocumentIdentity>), SQLError> {
    let parents = period_parents(
        context,
        foreign_key,
        local_values,
        &|table, id| {
            Ok(excluded_parents
                .iter()
                .any(|row| row.table == table && row.doc_id == id))
        },
        replacement_parent,
        true,
    )?;
    let Some(parents) = parents else {
        return Ok((false, Vec::new()));
    };
    let ids = parents
        .ids
        .map(|ids| ids.read()?.collect())
        .transpose()?
        .unwrap_or_default();
    Ok((parents.observation.covered, ids))
}

pub(crate) fn period_foreign_key_parent_rows(
    context: ConstraintContext<'_>,
    foreign_key: &ForeignKey,
    local_values: &[Value],
) -> Result<(bool, Option<PeriodParentIds>), SQLError> {
    let parents = period_parents(
        context,
        foreign_key,
        local_values,
        &|_, _| Ok(false),
        None,
        true,
    )?;
    Ok(parents.map_or((false, None), |parents| {
        (parents.observation.covered, parents.ids)
    }))
}

pub(crate) fn period_foreign_key_is_covered(
    context: ConstraintContext<'_>,
    foreign_key: &ForeignKey,
    local_values: &[Value],
    excluded_parents: &[PhysicalDocumentIdentity],
    replacement_parent: Option<(&PhysicalDocumentIdentity, &Document)>,
) -> Result<bool, SQLError> {
    period_foreign_key_coverage_excluding(
        context,
        foreign_key,
        local_values,
        &|table, id| {
            Ok(excluded_parents
                .iter()
                .any(|row| row.table == table && row.doc_id == id))
        },
        replacement_parent,
    )
}

pub(crate) fn period_foreign_key_coverage_excluding(
    context: ConstraintContext<'_>,
    foreign_key: &ForeignKey,
    local_values: &[Value],
    excluded_parents: &DeletedRowLookup<'_>,
    replacement_parent: Option<(&PhysicalDocumentIdentity, &Document)>,
) -> Result<bool, SQLError> {
    Ok(period_parents(
        context,
        foreign_key,
        local_values,
        excluded_parents,
        replacement_parent,
        false,
    )?
    .is_some_and(|parents| parents.observation.covered))
}

/// Whether a matching parent overlaps the child, as `PostgreSQL`'s temporal partition removal check requires.
pub fn period_foreign_key_overlap(
    context: ConstraintContext<'_>,
    foreign_key: &ForeignKey,
    local_values: &[Value],
) -> Result<bool, SQLError> {
    Ok(period_parents(
        context,
        foreign_key,
        local_values,
        &|_, _| Ok(false),
        None,
        false,
    )?
    .is_some_and(|parents| parents.observation.overlaps))
}

fn period_parents(
    context: ConstraintContext<'_>,
    foreign_key: &ForeignKey,
    local_values: &[Value],
    excluded_parents: &DeletedRowLookup<'_>,
    replacement_parent: Option<(&PhysicalDocumentIdentity, &Document)>,
    retain_ids: bool,
) -> Result<Option<PeriodParents>, SQLError> {
    super::authorize_foreign_key_parent_namespace(context, foreign_key)?;
    let key = PeriodKey::bind(context, &foreign_key.ref_table, &foreign_key.ref_columns)?;
    let Some((child_period, ordinary_values)) = local_values.split_last() else {
        return Err(SQLError::Internal(
            "PERIOD foreign key has no local period value".into(),
        ));
    };
    if ordinary_values.len() != key.ordinary.len() {
        return Err(SQLError::Internal(
            "PERIOD foreign key has a different number of local and referenced columns".into(),
        ));
    }
    let (subtype, children) = period_ranges(child_period, &key.ty)?;
    if children.is_empty() {
        return Ok(None);
    }
    let tables = uqa_sql::semantics::partition::foreign_key_scan_tables(
        context.partitions.catalog,
        &foreign_key.ref_table,
    )?;
    let bytes = context.memory.work_mem_bytes()?;
    let mut ranges = ParentRanges::new(subtype, bytes, context.cancellation.clone());
    let mut ids =
        retain_ids.then(|| ParentIds::new(tables.clone(), bytes, context.cancellation.clone()));
    let production = context.indexes.index_key_control()?;
    let scan = ParentScan {
        key,
        control: production.control(),
        context,
        subtype,
        ordinary_values,
        excluded_parents,
        replacement_parent,
    };
    for (ordinal, table) in tables.iter().enumerate() {
        scan.visit(table, &mut |doc_id, parent_ranges| {
            for range in parent_ranges {
                ranges.push(&range)?;
            }
            if let Some(ids) = &mut ids {
                ids.push(ordinal, doc_id)?;
            }
            Ok(())
        })?;
    }
    Ok(Some(PeriodParents {
        observation: ranges.observe(&children)?,
        ids: ids.map(ParentIds::finish).transpose()?,
    }))
}

pub(super) struct PeriodKey<'a> {
    pub column: &'a str,
    pub ty: uqa_sql::ColumnType,
    pub ordinary: &'a [String],
    collations: uqa_sql::catalog::collations::KeyCollations,
}

impl<'a> PeriodKey<'a> {
    pub fn bind(
        context: ConstraintContext<'_>,
        table: &str,
        columns: &'a [String],
    ) -> Result<Self, SQLError> {
        let (column, ordinary) = columns
            .split_last()
            .ok_or_else(|| SQLError::Internal("temporal key has no period column".into()))?;
        let definitions = context
            .partitions
            .catalog
            .try_describe_table(table)
            .map_err(|error| dml_storage_error("temporal key column lookup", error))?
            .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
        let collations =
            uqa_sql::catalog::collations::KeyCollations::from_columns(ordinary, &definitions)?;
        let ty = definitions
            .into_iter()
            .find(|definition| &definition.name == column)
            .ok_or_else(|| SQLError::UnknownColumn(format!("{table}.{column}")))?
            .ty;
        Ok(Self {
            column,
            ty,
            ordinary,
            collations,
        })
    }

    pub fn matches(
        &self,
        document: &Document,
        expected: &[Value],
        context: ConstraintContext<'_>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        for (position, (column, value)) in self.ordinary.iter().zip(expected).enumerate() {
            let actual = document.get(column).unwrap_or(&Value::Null);
            if matches!(actual, Value::Null)
                || matches!(value, Value::Null)
                || !self
                    .collations
                    .equal_at(position, actual, value, context.values, control)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

struct ParentScan<'a> {
    context: ConstraintContext<'a>,
    key: PeriodKey<'a>,
    control: uqa_core::memory::ProductionControl<'a>,
    subtype: uqa_sql::ast::RangeSubtype,
    ordinary_values: &'a [Value],
    excluded_parents: &'a DeletedRowLookup<'a>,
    replacement_parent: Option<(&'a PhysicalDocumentIdentity, &'a Document)>,
}

impl ParentScan<'_> {
    fn visit(
        &self,
        table: &str,
        visit: &mut dyn FnMut(uqa_core::DocId, Vec<CanonicalRange>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let control = uqa_storage::read_control::StorageReadControl::new(
            &uqa_core::memory::MemoryBudget::new(64 * 1024),
            self.context.cancellation,
        );
        let mut after = None;
        loop {
            let page = self
                .context
                .reads
                .table_doc_id_page(table, after, 128, &control)?;
            let Some(last) = page.last().copied() else {
                break;
            };
            after = Some(last);
            for &id in page.iter() {
                self.context.cancellation.check()?;
                if let Some(ranges) = self.ranges(table, id)? {
                    visit(id, ranges)?;
                }
            }
        }
        Ok(())
    }

    fn ranges(
        &self,
        table: &str,
        id: uqa_core::DocId,
    ) -> Result<Option<Vec<CanonicalRange>>, SQLError> {
        let replacement = self
            .replacement_parent
            .filter(|(identity, _)| identity.table == table && identity.doc_id == id)
            .map(|(_, document)| document);
        if replacement.is_none() && (self.excluded_parents)(table, id)? {
            return Ok(None);
        }
        let owned = if replacement.is_some() {
            None
        } else {
            Some(self.context.reads.get_document(table, id)?)
        };
        let parent = replacement
            .or_else(|| owned.as_ref().and_then(Option::as_ref))
            .ok_or_else(|| missing_document_error("PERIOD foreign-key parent scan", table, id))?;
        if !self
            .key
            .matches(parent, self.ordinary_values, self.context, &self.control)?
        {
            return Ok(None);
        }
        let period = parent.get(self.key.column).cloned().unwrap_or(Value::Null);
        if matches!(period, Value::Null) {
            return Ok(None);
        }
        let (subtype, ranges) = period_ranges(&period, &self.key.ty)?;
        if subtype != self.subtype {
            return Err(SQLError::TypeMismatch(
                "PERIOD foreign-key range subtypes do not match".into(),
            ));
        }
        Ok(Some(ranges))
    }
}
