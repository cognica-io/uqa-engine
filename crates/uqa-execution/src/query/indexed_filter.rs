//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reconcile selected storage indexes with cached command keys and retained private versions.

use super::document_changes::DocumentChanges;
use crate::catalog::index::value::FieldPredicate;
use crate::mutation::overlay::CommandIndexProbe;
use crate::storage_errors::storage_error;
use uqa_core::{CancellationToken, Payload, PostingEntry, PostingList, Predicate, Value};
use uqa_sql::SQLError;
use uqa_storage::DocumentStore;

pub struct OrderedIndexRead {
    pub cursor: Box<dyn uqa_storage::btree_index::OrderedIndexCursor>,
    pub source: crate::cumulative::access::ScanSource,
}

/// All inputs refer to the query's selected relation generation and original read allowance.
pub trait QueryIndexRead: Sync {
    /// Type descriptors for comparing fields of command and transaction versions.
    fn field_value_catalog(&self) -> Option<&dyn uqa_sql::expr::SQLValueCatalog> {
        None
    }

    /// Pin an ordered scalar range and record the same read dependencies as a membership probe.
    fn ordered_value_index(
        &self,
        _table: &str,
        _field: &str,
        _predicate: &Predicate,
        _descending: bool,
    ) -> Result<Option<OrderedIndexRead>, SQLError> {
        Ok(None)
    }

    /// Visit the complete unique tuple on the query generation. A declined probe has emitted no identities.
    fn visit_unique_tuple(
        &self,
        _table: &str,
        _probe: &crate::catalog::index::physical::EqualityProbe,
        _visit: &mut dyn FnMut(uqa_core::DocId) -> Result<(), SQLError>,
    ) -> Result<bool, SQLError> {
        Ok(false)
    }

    /// Probe stored values and record the original serializable predicate observation.
    fn value_index_scan(
        &self,
        table: &str,
        field: &str,
        predicate: &Predicate,
    ) -> Result<Option<PostingList>, SQLError>;
    /// Visit support without collecting a posting list, retaining the same selected snapshot and predicate observation. Return the chosen access path. An unsupported predicate returns None without a callback.
    fn visit_value_index(
        &self,
        table: &str,
        field: &str,
        predicate: &Predicate,
        visit: &mut dyn FnMut(uqa_core::DocId) -> Result<(), SQLError>,
    ) -> Result<Option<crate::cumulative::access::ScanSource>, SQLError>;
    fn command_overlay_changes(&self, table: &str) -> Result<Option<DocumentChanges>, SQLError>;
    /// Capture command-only masks together with cached matches from the same frame stack.
    fn exact_command_matches(
        &self,
        table: &str,
        field: &str,
        value: &Value,
    ) -> Result<CommandIndexProbe, SQLError>;
    /// Capture every cached command match before returning its exact frame mask. The callback captures identities and must not reenter the engine.
    fn visit_exact_command_matches(
        &self,
        table: &str,
        field: &str,
        value: &Value,
        visit: &mut dyn FnMut(uqa_core::DocId) -> Result<(), SQLError>,
    ) -> Result<DocumentChanges, SQLError>;
}

pub fn scan(
    reads: &dyn QueryIndexRead,
    table: &str,
    field: &str,
    predicate: &Predicate,
    cancellation: &CancellationToken,
) -> Result<Option<PostingList>, SQLError> {
    let Some(indexed) = reads.value_index_scan(table, field, predicate)? else {
        return Ok(None);
    };
    let changes = reads.command_overlay_changes(table)?;
    let field_predicate = FieldPredicate {
        predicate,
        catalog: reads.field_value_catalog(),
    };
    if changes.as_ref().is_some_and(DocumentChanges::has_changes) {
        if let Predicate::Equals(value) = predicate {
            if crate::catalog::index::value::field_is_index_safe(value) {
                if matches!(value, Value::Null) {
                    return Ok(Some(PostingList::from_sorted_unchecked(Vec::new())));
                }
                let command = reads.exact_command_matches(table, field, value)?;
                return merge_exact(
                    indexed,
                    &changes.expect("changed rows").without_staged(),
                    command,
                    field,
                    field_predicate,
                    cancellation,
                )
                .map(Some);
            }
        }
    }
    merge_changes(indexed, changes, field, field_predicate, cancellation).map(Some)
}

fn merge_exact(
    indexed: PostingList,
    fixed: &DocumentChanges,
    command: CommandIndexProbe,
    field: &str,
    predicate: FieldPredicate<'_>,
    cancellation: &CancellationToken,
) -> Result<PostingList, SQLError> {
    let error = |error| storage_error("read indexed query changes", &error);
    let mut entries = Vec::with_capacity(indexed.len());
    for entry in indexed.entries() {
        cancellation.check()?;
        if !command
            .changes
            .contains_change(entry.doc_id)
            .map_err(error)?
            && !fixed.contains_change(entry.doc_id).map_err(error)?
        {
            entries.push(entry.clone());
        }
    }
    // Fixed portal/transaction versions retain their original source. Command keys above them are never obtained by traversing these changes.
    for change in fixed.changes() {
        cancellation.check()?;
        let (id, present) = change.map_err(error)?;
        if present
            && !command.changes.contains_change(id).map_err(error)?
            && predicate.matches(fixed.get_field(id, field).map_err(error)?.as_ref())?
        {
            entries.push(PostingEntry::new(id, Payload::default()));
        }
    }
    for &id in command.matches.iter() {
        cancellation.check()?;
        entries.push(PostingEntry::new(id, Payload::default()));
    }
    entries.sort_unstable_by_key(|entry| entry.doc_id);
    Ok(PostingList::from_sorted_unchecked(entries))
}

fn merge_changes(
    indexed: PostingList,
    changes: Option<DocumentChanges>,
    field: &str,
    predicate: FieldPredicate<'_>,
    cancellation: &CancellationToken,
) -> Result<PostingList, SQLError> {
    let Some(changes) = changes.filter(DocumentChanges::has_changes) else {
        return Ok(indexed);
    };
    let error = |error| storage_error("read indexed command changes", &error);
    let mut candidates = indexed.entries().iter().peekable();
    let mut entries = Vec::with_capacity(indexed.len());
    for change in changes.changes() {
        cancellation.check()?;
        let (id, present) = change.map_err(error)?;
        while candidates.peek().is_some_and(|entry| entry.doc_id < id) {
            entries.push(candidates.next().expect("a peeked candidate").clone());
        }
        if candidates.peek().is_some_and(|entry| entry.doc_id == id) {
            candidates.next();
        }
        if present && predicate.matches(changes.get_field(id, field).map_err(error)?.as_ref())? {
            entries.push(PostingEntry::new(id, Payload::default()));
        }
    }
    entries.extend(candidates.cloned());
    Ok(PostingList::from_sorted_unchecked(entries))
}

#[cfg(test)]
mod tests;
