//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A secondary order of one immutable, evaluated key map. Only the map is
//! durable. Every snapshot forks the exact ordering derived from its keys.

use super::{storage, CapturedValueIndex, ValueIndexCache};
use crate::{catalog::index::ordered::OrderedIndex, query::document_changes::DocumentChanges};
use std::sync::{Arc, OnceLock};
use uqa_core::{memory::Budgeted, DocId, Value};
use uqa_sql::SQLError;
use uqa_storage::{btree_index::retained::ComparisonIndex, read_control::StorageReadControl};

// A native index needs no additional allocation. Unpublished versions may
// race to finish the same pure comparisons without waiting on a callback.
type Root = Arc<OnceLock<ComparisonIndex>>;

#[derive(Default, Clone)]
pub(super) struct ComparisonCache(OnceLock<Root>);

pub struct ComparisonSnapshot {
    root: Root,
    source: Option<Budgeted<CapturedValueIndex>>,
    limit: usize,
}

pub struct ComparisonInput {
    pub snapshot: ComparisonSnapshot,
    pub staged: DocumentChanges,
    pub control: StorageReadControl,
}

pub(crate) struct Replacement {
    source: Root,
    edited: ComparisonIndex,
}

impl ValueIndexCache {
    /// Pin the source before releasing the catalog's index guard. A warm
    /// snapshot only retains the root, even when the key map has spilled.
    pub fn comparison_snapshot(
        &self,
        control: &StorageReadControl,
    ) -> Result<ComparisonSnapshot, SQLError> {
        let root = self.comparison.0.get_or_init(Root::default);
        let source = if root.get().is_some() {
            None
        } else {
            Some(self.capture_values(control).map_err(storage)?)
        };
        Ok(ComparisonSnapshot {
            root: Arc::clone(root),
            source,
            limit: self.limit,
        })
    }

    pub(crate) fn active_order(&self) -> Option<ComparisonSnapshot> {
        let root = self.comparison.0.get()?;
        root.get()?;
        Some(ComparisonSnapshot {
            root: Arc::clone(root),
            source: None,
            limit: self.limit,
        })
    }
}

impl ComparisonCache {
    pub(super) fn changed(&self, replacement: Option<Replacement>) -> Self {
        let Some(change) = replacement else {
            return Self::default();
        };
        if self
            .0
            .get()
            .is_some_and(|root| Arc::ptr_eq(root, &change.source))
        {
            Self(OnceLock::from(Arc::new(OnceLock::from(change.edited))))
        } else {
            // An intervening publication selected a new key map. Its next
            // reader will order that map, never a stale structural fork.
            Self::default()
        }
    }
}

impl ComparisonSnapshot {
    pub(crate) fn ordered(&self, driver: &OrderedIndex<'_>) -> Result<ComparisonIndex, SQLError> {
        if let Some(tree) = self.root.get() {
            return Ok(tree.clone());
        }
        let values = self
            .source
            .as_ref()
            .ok_or_else(|| SQLError::Internal("missing comparison index input".into()))?;
        let mut tree = ComparisonIndex::new(self.limit);
        let mut failure = None;
        let result = values.visit(&mut |id, value| {
            if !matches!(value, Value::Null) {
                if let Err(error) = driver.insert(&mut tree, id, value) {
                    failure = Some(error);
                    return Err(uqa_storage::StorageBackendError::Other(
                        "comparison failed".into(),
                    ));
                }
            }
            Ok(())
        });
        if let Some(error) = failure {
            return Err(error);
        }
        result.map_err(storage)?;
        Ok(self.root.get_or_init(|| tree).clone())
    }

    pub(crate) fn prepare(
        self,
        driver: &OrderedIndex<'_>,
        id: DocId,
        value: Option<&Value>,
    ) -> Result<Replacement, SQLError> {
        let mut edited = self.ordered(driver)?;
        driver.replace(&mut edited, id, value)?;
        Ok(Replacement {
            source: self.root,
            edited,
        })
    }
}

impl ComparisonInput {
    /// Select the same evaluated version as the mutating command. Do not
    /// reevaluate an expression after its function or predicate has changed.
    pub(crate) fn original_key(&self, field: &str, id: DocId) -> Result<Option<Value>, SQLError> {
        if let Some(row) = self.staged.staged_row(id).map_err(storage)? {
            return row
                .map(|row| row.evaluated_index_key(field).cloned())
                .transpose();
        }
        if let Some(source) = &self.snapshot.source {
            return Ok(source
                .value(id)
                .map_err(storage)?
                .map(|value| (*value).clone()));
        }
        let tree = self
            .snapshot
            .root
            .get()
            .ok_or_else(|| SQLError::Internal("missing comparison index input".into()))?;
        Ok(tree
            .get(id, &self.control)
            .map_err(storage)?
            .map(|value| (*value).clone()))
    }

    /// Apply the newest command version once. Predicate rejection is stored as
    /// NULL, while a nullable key still has a row envelope.
    pub(crate) fn visible(
        &self,
        driver: &OrderedIndex<'_>,
        physical_key: &str,
        ignored: Option<DocId>,
    ) -> Result<ComparisonIndex, SQLError> {
        let mut tree = self.snapshot.ordered(driver)?;
        if let Some(id) = ignored {
            driver.replace(&mut tree, id, None)?;
        }
        for change in self.staged.changes() {
            let (id, _) = change.map_err(storage)?;
            if Some(id) == ignored {
                continue;
            }
            let row = self
                .staged
                .staged_row(id)
                .map_err(storage)?
                .ok_or_else(|| SQLError::Internal("missing command version".into()))?;
            let value = row
                .as_ref()
                .map(|row| row.evaluated_index_key(physical_key))
                .transpose()?;
            driver.replace(&mut tree, id, value)?;
        }
        Ok(tree)
    }
}
