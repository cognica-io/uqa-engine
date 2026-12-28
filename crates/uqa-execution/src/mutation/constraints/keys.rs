//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Temporal key validation and deterministic uniqueness reservations.
use super::{
    dml_storage_error, missing_document_error, ConstraintContext, DocId, Document,
    EnforcedKeyExecution, SQLError, TableKeyConstraint, Value,
};
use crate::mutation::{referential::checks::RowConstraintCheck, staging::UpdatePlacement};
use sha2::{Digest, Sha256};
use uqa_sql::semantics::period::{period_ranges, period_values_overlap};

pub fn without_overlaps_conflict(
    context: ConstraintContext<'_>,
    table: &str,
    constraint: &TableKeyConstraint,
    document: &Document,
    ignored_doc_id: Option<DocId>,
) -> Result<bool, SQLError> {
    Ok(overlapping_row(context, table, constraint, document, ignored_doc_id)?.is_some())
}

fn overlapping_row(
    context: ConstraintContext<'_>,
    table: &str,
    constraint: &TableKeyConstraint,
    document: &Document,
    ignored_doc_id: Option<DocId>,
) -> Result<Option<Document>, SQLError> {
    let key = super::period::PeriodKey::bind(context, table, &constraint.columns)?;
    let period_column = key.column;
    let candidate_period = document.get(period_column).cloned().unwrap_or(Value::Null);
    if matches!(candidate_period, Value::Null) {
        return Ok(None);
    }
    let (_, candidate_ranges) = period_ranges(&candidate_period, &key.ty)?;
    if candidate_ranges.is_empty() {
        let relation = uqa_core::RelationIdentity::from_legacy_name(table)
            .map_or_else(|_| table.to_string(), |identity| identity.name);
        return Err(SQLError::Routine {
            sqlstate: "23514".into(),
            message: format!(
                "empty WITHOUT OVERLAPS value found in column \"{period_column}\" in relation \"{relation}\""
            ),
        });
    }
    let ordinary = key
        .ordinary
        .iter()
        .map(|column| document.get(column).cloned().unwrap_or(Value::Null))
        .collect::<Vec<_>>();
    let production = context.indexes.index_key_control()?;
    let ids = crate::mutation::candidate_ids::CandidateIds::from_pages(
        context.memory.work_mem_bytes()?,
        context.cancellation,
        |after, limit, control| {
            context
                .reads
                .table_doc_id_page(table, after, limit, control)
        },
    )?;
    for row in ids.read_rows()? {
        let (_, doc_id) = row?;
        if ignored_doc_id == Some(doc_id) {
            continue;
        }
        let Some(existing) = context.reads.get_document(table, doc_id)? else {
            return Err(missing_document_error(
                "WITHOUT OVERLAPS scan",
                table,
                doc_id,
            ));
        };
        if !key.matches(&existing, &ordinary, context, &production.control())? {
            continue;
        }
        let existing_period = existing.get(period_column).cloned().unwrap_or(Value::Null);
        if matches!(existing_period, Value::Null) {
            continue;
        }
        if period_values_overlap(&candidate_period, &existing_period, &key.ty)? {
            return Ok(Some(existing));
        }
    }
    Ok(None)
}

pub(crate) fn validate_period_exclusion(
    context: ConstraintContext<'_>,
    table: &str,
    key: &uqa_sql::catalog::index::EnforcedKey,
    document: &Document,
    ignored: Option<DocId>,
    building: bool,
) -> Result<(), SQLError> {
    let Some(other) = overlapping_row(context, table, key, document, ignored)? else {
        return Ok(());
    };
    Err(period_violation(
        context, table, key, document, &other, building,
    )?)
}

fn period_violation(
    context: ConstraintContext<'_>,
    table: &str,
    key: &uqa_sql::catalog::index::EnforcedKey,
    document: &Document,
    other: &Document,
    building: bool,
) -> Result<SQLError, SQLError> {
    let name = key
        .name
        .as_deref()
        .ok_or_else(|| SQLError::Internal("temporal constraint has no name".into()))?;
    let describe = |row: &Document| {
        let values = key
            .columns
            .iter()
            .map(|column| row.get(column).cloned().unwrap_or(Value::Null))
            .collect::<Vec<_>>();
        super::enforced_key_description(context, table, key, &values)
    };
    let (message, other_key) = if building {
        (
            format!("could not create exclusion constraint \"{name}\""),
            "key",
        )
    } else {
        (
            format!("conflicting key value violates exclusion constraint \"{name}\""),
            "existing key",
        )
    };
    let detail = describe(document)?
        .zip(describe(other)?)
        .map(|(candidate, other)| format!("Key {candidate} conflicts with {other_key} {other}."));
    Ok(SQLError::Diagnostic {
        sqlstate: "23P01".into(),
        message,
        detail,
        hint: None,
    }
    .on_table_constraint(table, name))
}

pub fn lock_document_key_dependencies(
    context: ConstraintContext<'_>,
    table: &str,
    document: &Document,
    previous: Option<(DocId, &Document)>,
) -> Result<Vec<crate::row_locks::RowLockAcquisition>, SQLError> {
    lock_changed_keys(context, table, Some(document), previous)
}

pub(crate) fn lock_deleted_keys(
    context: ConstraintContext<'_>,
    table: &str,
    id: DocId,
    previous: &Document,
) -> Result<(), SQLError> {
    lock_changed_keys(context, table, None, Some((id, previous))).map(|_| ())
}

fn lock_changed_keys(
    context: ConstraintContext<'_>,
    table: &str,
    document: Option<&Document>,
    old_document: Option<(DocId, &Document)>,
) -> Result<Vec<crate::row_locks::RowLockAcquisition>, SQLError> {
    let canonical_table = context
        .partitions
        .catalog
        .try_resolve_table_name(table)
        .map_err(|error| dml_storage_error("key-lock table resolution", error))?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    let constraints = context
        .catalog
        .enforced_keys(&canonical_table)
        .map_err(|error| dml_storage_error("key-lock constraint lookup", error))?;
    let mut lock_keys = std::collections::BTreeSet::new();
    let mut representatives = Vec::new();
    for constraint in constraints {
        if crate::catalog::index::ordered::comparison_order(
            &constraint.key_order,
            &constraint.key_types,
        ) {
            let incoming = document
                .map(|document| constraint.values(context, table, document))
                .transpose()?
                .flatten()
                .map(|values| Value::Row(values.into()));
            let previous = old_document
                .map(|(id, _)| previous_comparison_key(context, &canonical_table, &constraint, id))
                .transpose()?
                .flatten();
            for value in previous.iter().chain(&incoming) {
                let (key, identity) = reserve_comparison_key(context, &constraint, value)?;
                lock_keys.insert(key);
                representatives.push(identity);
            }
            continue;
        }
        let Some(document) = document else { continue };
        let Some(values) = constraint.values(context, table, document)? else {
            continue;
        };
        if old_document
            .map(|(_, old_document)| constraint.values(context, table, old_document))
            .transpose()?
            .flatten()
            .as_ref()
            == Some(&values)
        {
            continue;
        }
        let lock_values = if constraint.without_overlaps {
            &values[..values.len().saturating_sub(1)]
        } else {
            values.as_slice()
        };
        let mut keys =
            crate::distinct::canonical_row_lock_keys_with_catalog(lock_values, context.values)
                .map_err(crate::physical::physical_exec_error)?;
        if let std::borrow::Cow::Owned(selected) =
            constraint.comparison_values(context, lock_values)?
        {
            keys.push(
                crate::distinct::canonical_constraint_key(&selected, Some(context.values))
                    .map_err(crate::physical::physical_exec_error)?,
            );
        }
        let mut digest = Sha256::new();
        digest.update(b"uqa-key-lock-v2");
        update_key_lock_digest(&mut digest, canonical_table.as_bytes())?;
        digest.update([match constraint.kind {
            uqa_sql::ast::TableKeyConstraintKind::PrimaryKey => 0,
            uqa_sql::ast::TableKeyConstraintKind::Unique => 1,
        }]);
        digest.update([u8::from(constraint.nulls_not_distinct)]);
        digest.update([u8::from(constraint.without_overlaps)]);
        let identity = match &constraint.index_catalog {
            Some(index) => index.identity.object_id.to_vec(),
            None => serde_json::to_vec(&constraint.keys)
                .map_err(|error| SQLError::Internal(error.to_string()))?,
        };
        digest.update([u8::from(constraint.index_catalog.is_some())]);
        update_key_lock_digest(&mut digest, &identity)?;
        for key in keys {
            let mut digest = digest.clone();
            update_key_lock_digest(&mut digest, &key)?;
            let digest: [u8; 32] = digest.finalize().into();
            lock_keys.insert(digest);
        }
    }

    let acquisitions = acquire_keys(context, table, lock_keys)?;
    // Each granted row lock now owns the pin through commit or rollback.
    drop(representatives);
    Ok(acquisitions)
}

fn acquire_keys(
    context: ConstraintContext<'_>,
    table: &str,
    lock_keys: std::collections::BTreeSet<[u8; 32]>,
) -> Result<Vec<crate::row_locks::RowLockAcquisition>, SQLError> {
    let has_reservations = !lock_keys.is_empty();
    let mut acquisitions = Vec::new();
    let mut keys = lock_keys.into_iter();
    while let Some(first) = keys.next() {
        if keys.len() == 0 {
            acquisitions.extend(key_acquisition(
                context.transactions.lock_key_reservation(first, table)?,
            )?);
            continue;
        }
        let chunk = std::iter::once(first)
            .chain(keys.by_ref().take(63))
            .collect::<Vec<_>>();
        for result in context.transactions.lock_key_reservations(&chunk, table)? {
            acquisitions.extend(key_acquisition(result)?);
        }
    }
    if has_reservations {
        // A competing writer can publish and release this reservation after our initial snapshot but immediately before acquisition. That grant does not report a wait, so every reservation boundary must refresh the READ COMMITTED snapshot before conflict lookup.
        context.transactions.refresh_explicit_statement_snapshot()?;
    }
    Ok(acquisitions)
}

fn previous_comparison_key(
    context: ConstraintContext<'_>,
    table: &str,
    constraint: &uqa_sql::catalog::index::EnforcedKey,
    id: DocId,
) -> Result<Option<Value>, SQLError> {
    let index = constraint.index_catalog.as_ref().ok_or_else(|| {
        SQLError::Internal("comparison reservation requires an index identity".into())
    })?;
    let input = context.indexes.comparison_input(table, index)?;
    let key = input.original_key(&index.physical_key, id)?;
    match &key {
        Some(Value::Row(row)) => Ok(super::index_keys::participates(constraint, row.values())
            .then_some(key)
            .flatten()),
        None | Some(Value::Null) => Ok(None),
        _ => Err(SQLError::Internal("invalid stored comparison tuple".into())),
    }
}

fn reserve_comparison_key(
    context: ConstraintContext<'_>,
    constraint: &uqa_sql::catalog::index::EnforcedKey,
    key: &Value,
) -> Result<([u8; 32], crate::row_locks::KeyReservationIdentity), SQLError> {
    let index = constraint.index_catalog.as_ref().ok_or_else(|| {
        SQLError::Internal("comparison reservation requires an index identity".into())
    })?;
    let control = uqa_storage::read_control::StorageReadControl::new(
        &uqa_core::memory::MemoryBudget::new(context.memory.work_mem_bytes()?),
        context.cancellation,
    );
    let comparison = crate::catalog::index::ordered::IndexEquality::for_key(
        constraint,
        context.values,
        control.production_control(),
    )?;
    context
        .transactions
        .reservation_manager()
        .comparison_identity(index.identity.object_id, key, &control, |stored| {
            let (Value::Row(left), Value::Row(right)) = (key, stored) else {
                return Err(SQLError::Internal(
                    "invalid comparison reservation key".into(),
                ));
            };
            comparison.equal(left.values(), right.values())
        })
}

fn key_acquisition(
    result: crate::row_locks::LockAcquire,
) -> Result<Option<crate::row_locks::RowLockAcquisition>, SQLError> {
    match result {
        crate::row_locks::LockAcquire::Granted { acquisition, .. } => Ok(acquisition),
        crate::row_locks::LockAcquire::Skipped => Err(SQLError::Internal(
            "blocking key reservation unexpectedly skipped a key".into(),
        )),
    }
}

fn update_key_lock_digest(digest: &mut Sha256, part: &[u8]) -> Result<(), SQLError> {
    let len = u64::try_from(part.len())
        .map_err(|_| SQLError::Internal("key-lock digest part exceeds u64".into()))?;
    digest.update(len.to_be_bytes());
    digest.update(part);
    Ok(())
}

pub fn validate_key_constraints(
    context: ConstraintContext<'_>,
    table: &str,
    document: &Document,
    ignored_doc_id: Option<DocId>,
) -> Result<(), SQLError> {
    // Ignoring the row's own identity also applies to schema validation; it does not establish that existing index entries can be retained. Only a rewrite with an explicit previous image may skip unchanged inputs.
    validate_key_constraints_with_previous(context, table, document, ignored_doc_id, None)
}

pub fn validate_key_constraints_with_previous(
    context: ConstraintContext<'_>,
    table: &str,
    document: &Document,
    ignored_doc_id: Option<DocId>,
    previous: Option<&Document>,
) -> Result<(), SQLError> {
    let checks = KeyChecks::prepare(context, table, document)?;
    let update = previous.map(|row| UpdatePlacement::same_page(checks.inputs_unchanged(row)));
    checks.validate(ignored_doc_id, update, None).map(drop)
}

/// Retain one set of index definitions for both the heap decision and the
/// following key checks. A rejected index entry still leaves an attempted heap write.
pub(in crate::mutation) struct KeyChecks<'a> {
    context: ConstraintContext<'a>,
    table: &'a str,
    document: &'a Document,
    constraints: Vec<uqa_sql::catalog::index::EnforcedKey>,
    indexes: std::sync::Arc<crate::catalog::index::physical::PhysicalIndexDefinitions>,
}

impl<'a> KeyChecks<'a> {
    pub(in crate::mutation) fn prepare(
        context: ConstraintContext<'a>,
        table: &'a str,
        document: &'a Document,
    ) -> Result<Self, SQLError> {
        let constraints = context
            .catalog
            .enforced_keys(table)
            .map_err(|err| dml_storage_error("constraint validation", err))?;
        let indexes = context.indexes.index_definitions()?;
        Ok(Self {
            context,
            table,
            document,
            constraints,
            indexes,
        })
    }

    pub(in crate::mutation) fn stored_inputs_unchanged(
        &self,
        field_changed: impl Fn(&str, &Value) -> Result<bool, SQLError>,
        compare_row: impl FnOnce(&dyn Fn(&Document) -> bool) -> Result<bool, SQLError>,
    ) -> Result<bool, SQLError> {
        self.indexes.stored_inputs_unchanged(
            self.table,
            &self.constraints,
            self.document,
            field_changed,
            compare_row,
        )
    }

    pub(in crate::mutation) fn inputs_unchanged(&self, previous: &Document) -> bool {
        self.indexes
            .inputs_unchanged(self.table, &self.constraints, previous, self.document)
    }

    pub(in crate::mutation) fn validate(
        self,
        ignored_doc_id: Option<DocId>,
        update: Option<UpdatePlacement>,
        inserted: Option<DocId>,
    ) -> Result<Vec<RowConstraintCheck>, SQLError> {
        let mut rechecks = Vec::new();
        let retain_entries = update == Some(UpdatePlacement::HeapOnly);
        let Self {
            context,
            table,
            document,
            constraints,
            indexes,
        } = self;
        for constraint in constraints {
            // PostgreSQL retains entries only when no indexed input changes, including expression, predicate and INCLUDE dependencies in other indexes.
            if retain_entries && !constraint.without_overlaps {
                continue;
            }
            let Some(conflict) =
                key_conflict(context, table, &constraint, document, ignored_doc_id)?
            else {
                continue;
            };
            if let Some(row) = inserted.filter(|_| constraint.deferrability.is_deferrable()) {
                let identity = constraint.catalog_identity.ok_or_else(|| {
                    SQLError::Internal("deferrable constraint has no catalog identity".into())
                })?;
                rechecks.push(RowConstraintCheck::unique(table, row, identity)?);
            } else {
                return Err(conflict.violation(context, table, &constraint, document)?);
            }
        }
        if !retain_entries {
            indexes.validate_key_comparisons(
                context,
                table,
                document,
                if update.is_some() {
                    None
                } else {
                    ignored_doc_id
                },
            )?;
        }
        Ok(rechecks)
    }
}

enum KeyConflict {
    Unique(Vec<Value>),
    Period(Document),
}

impl KeyConflict {
    fn violation(
        self,
        context: ConstraintContext<'_>,
        table: &str,
        key: &uqa_sql::catalog::index::EnforcedKey,
        document: &Document,
    ) -> Result<SQLError, SQLError> {
        match self {
            Self::Period(other) => period_violation(context, table, key, document, &other, false),
            Self::Unique(values) => {
                let name = key
                    .name
                    .as_deref()
                    .ok_or_else(|| SQLError::Internal("unique index has no name".into()))?;
                Ok(SQLError::Diagnostic {
                    sqlstate: "23505".into(),
                    message: format!("duplicate key value violates unique constraint \"{name}\""),
                    detail: super::diagnostics::unique_key_detail(context, table, key, &values)?,
                    hint: None,
                }
                .on_table_constraint(table, name))
            }
        }
    }
}

fn key_conflict(
    context: ConstraintContext<'_>,
    table: &str,
    key: &uqa_sql::catalog::index::EnforcedKey,
    document: &Document,
    ignored: Option<DocId>,
) -> Result<Option<KeyConflict>, SQLError> {
    let Some(values) = key.values(context, table, document)? else {
        return Ok(None);
    };
    if key.without_overlaps {
        return Ok(
            overlapping_row(context, table, key, document, ignored)?.map(KeyConflict::Period)
        );
    }
    let conflict = key.find_conflict(context, table, &values, ignored)?;
    Ok(conflict
        .filter(|id| Some(*id) != ignored)
        .map(|_| KeyConflict::Unique(values)))
}

/// A possible conflict is checked against the live index and current row at
/// the end of the statement or when its transaction switches to immediate mode.
pub(in crate::mutation) fn recheck_key(
    context: ConstraintContext<'_>,
    table: &str,
    id: DocId,
    object_id: [u8; 16],
    statement_end: bool,
) -> Result<(), SQLError> {
    let keys = context
        .catalog
        .enforced_keys(table)
        .map_err(|err| dml_storage_error("constraint recheck", err))?;
    let Some(key) = keys.iter().find(|key| {
        key.catalog_identity
            .is_some_and(|identity| identity.object_id == object_id)
    }) else {
        return Ok(());
    };
    if statement_end {
        let identity = uqa_sql::catalog::constraints::ConstraintIdentity {
            relation: uqa_core::RelationIdentity::from_legacy_name(table)
                .map_err(SQLError::Internal)?,
            name: key
                .name
                .clone()
                .ok_or_else(|| SQLError::Internal("deferred constraint has no name".into()))?,
            object_id: Some(object_id),
        };
        let row = crate::row_locks::RowLockKey {
            table: context.locks.lock_manager().table_key(table),
            doc_id: id,
        };
        if context
            .transactions
            .defer_key_recheck(identity, row, key.deferrability)?
        {
            return Ok(());
        }
    }
    let Some(document) = context.reads.get_document(table, id)? else {
        return Ok(());
    };
    if let Some(conflict) = key_conflict(context, table, key, &document, Some(id))? {
        return Err(conflict.violation(context, table, key, &document)?);
    }
    Ok(())
}
