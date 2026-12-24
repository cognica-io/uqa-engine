//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bounded seeks over the physical lookup projection: one key for a value, one interval of keys for a range. Unsupported stored comparison domains decline before returning candidates.

use super::{decode_doc_id, equality, DocId, Result, Value};
use rusqlite::{
    params,
    types::{ToSqlOutput, ValueRef},
    Connection,
};
use std::ops::Bound;
use uqa_core::memory::BudgetedVec;
use uqa_storage::read_control::StorageReadControl;

#[cfg(test)]
thread_local! { pub(super) static PROBE_VM_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

#[cfg(test)]
pub(crate) mod private_work {
    use std::cell::Cell;

    thread_local! {
        pub(crate) static SEEKS: Cell<usize> = const { Cell::new(0) };
        pub(crate) static VISITS: Cell<usize> = const { Cell::new(0) };
        pub(crate) static COUNTERPARTS: Cell<usize> = const { Cell::new(0) };
        pub(crate) static DECODES: Cell<usize> = const { Cell::new(0) };
    }
}

/// The keys that a probe selects in one index: the key of a value, or the keys between the keys of two values.
pub(crate) struct IndexProbe {
    keys: Keys,
}

enum Keys {
    One(BudgetedVec<u8>),
    Between(Bound<BudgetedVec<u8>>, Bound<BudgetedVec<u8>>),
}

impl IndexProbe {
    pub(super) fn equal(value: &Value, control: &StorageReadControl) -> Result<Option<Self>> {
        Ok(equality::key(value, control)?.map(|key| Self {
            keys: Keys::One(key),
        }))
    }

    /// The values between two ends as Core orders them. `None` when an end has no key.
    pub(super) fn range(
        low: Bound<&Value>,
        high: Bound<&Value>,
        control: &StorageReadControl,
    ) -> Result<Option<Self>> {
        let key = |end: Bound<&Value>| -> Result<Option<Bound<BudgetedVec<u8>>>> {
            Ok(match end {
                Bound::Unbounded => Some(Bound::Unbounded),
                Bound::Included(value) => equality::key(value, control)?.map(Bound::Included),
                Bound::Excluded(value) => equality::key(value, control)?.map(Bound::Excluded),
            })
        };
        let (Some(low), Some(high)) = (key(low)?, key(high)?) else {
            return Ok(None);
        };
        Ok(Some(Self {
            keys: Keys::Between(low, high),
        }))
    }

    pub(crate) fn matches(
        &self,
        value: &Value,
        control: &StorageReadControl,
    ) -> Result<Option<bool>> {
        Ok(equality::key(value, control)?.map(|key| match &self.keys {
            Keys::One(selected) => *key == **selected,
            Keys::Between(low, high) => {
                let above = match low {
                    Bound::Unbounded => true,
                    Bound::Included(low) => *key >= **low,
                    Bound::Excluded(low) => *key > **low,
                };
                let below = match high {
                    Bound::Unbounded => true,
                    Bound::Included(high) => *key <= **high,
                    Bound::Excluded(high) => *key < **high,
                };
                above && below
            }
        }))
    }

    /// Whether the index answers for a value that a session changed: the value has a key, and for an interval that key is a scalar's. A row orders its fields by their declared types where a comparison does, so an interval declines one that a session wrote as it declines one that is stored.
    pub(crate) fn answers(&self, value: &Value, control: &StorageReadControl) -> Result<bool> {
        Ok(
            equality::key(value, control)?.is_some_and(|key| match &self.keys {
                Keys::One(_) => true,
                Keys::Between(..) => *key < super::order::AFTER_SCALARS[..],
            }),
        )
    }

    pub(crate) fn equality_key(&self) -> Option<&[u8]> {
        match &self.keys {
            Keys::One(key) => Some(key),
            Keys::Between(..) => None,
        }
    }

    /// An interval is collected and ordered before it is delivered; the postings of one key arrive in document order.
    pub(crate) fn is_interval(&self) -> bool {
        matches!(self.keys, Keys::Between(..))
    }

    #[cfg(test)]
    pub(crate) fn read(
        &self,
        connection: &Connection,
        table: &str,
        field: ValueRef<'_>,
        control: &StorageReadControl,
    ) -> Result<Option<BudgetedVec<DocId>>> {
        let mut ids = BudgetedVec::new(control.memory());
        let supported = self.visit(connection, table, field, control, &mut |id| {
            ids.push(id)?;
            Ok(true)
        })?;
        Ok(supported.then_some(ids))
    }

    /// Visit the selected postings in document order while `visit` returns true. Returns false without visiting when the index cannot answer: it is incomplete, holds a value without a key, or the postings of an interval exceed the caller's memory.
    pub(crate) fn visit(
        &self,
        connection: &Connection,
        table: &str,
        field: ValueRef<'_>,
        control: &StorageReadControl,
        visit: &mut dyn FnMut(DocId) -> Result<bool>,
    ) -> Result<bool> {
        if !super::coverage::complete(connection, table, field)?
            || !supported_domain(connection, table, field, control)?
        {
            return Ok(false);
        }
        match &self.keys {
            Keys::One(key) => {
                // The postings of one key follow in document order.
                let mut statement = connection.prepare_cached("SELECT doc_id FROM _btree_equality_keys WHERE table_name = ?1 AND field = ?2 AND equality_key = ?3 ORDER BY doc_id")?;
                control.check()?;
                let mut rows =
                    statement.query(params![table, ToSqlOutput::Borrowed(field), &**key])?;
                while let Some(row) = rows.next()? {
                    control.check()?;
                    if !visit(decode_doc_id(row.get(0)?)?)? {
                        break;
                    }
                }
                drop(rows);
                #[cfg(test)]
                PROBE_VM_STEPS.set(
                    PROBE_VM_STEPS.get()
                        + statement.reset_status(rusqlite::StatementStatus::VmStep) as usize,
                );
                Ok(true)
            }
            Keys::Between(low, high) => {
                // A row orders its fields by their declared types where a comparison does, and the keys order them as Core does: an index that holds one has no interval for a comparison.
                if !scalar_domain(connection, table, field, control)? {
                    return Ok(false);
                }
                let Some(ids) = interval(connection, table, field, low, high, control)? else {
                    return Ok(false);
                };
                for &id in ids.iter() {
                    control.check()?;
                    if !visit(id)? {
                        break;
                    }
                }
                Ok(true)
            }
        }
    }
}

/// The postings between two keys, which the index holds in key order, in document order. `None` when they exceed the caller's memory: the caller then answers without the index.
fn interval(
    connection: &Connection,
    table: &str,
    field: ValueRef<'_>,
    low: &Bound<BudgetedVec<u8>>,
    high: &Bound<BudgetedVec<u8>>,
    control: &StorageReadControl,
) -> Result<Option<BudgetedVec<DocId>>> {
    let mut ids = BudgetedVec::new(control.memory());
    let mut fits = true;
    Interval {
        low,
        high,
        descending: false,
        after: None,
    }
    .visit(connection, table, field, control, &mut |id, _| {
        fits = ids.push(id).is_ok();
        Ok(fits)
    })?;
    if !fits {
        return Ok(None);
    }
    ids.sort_unstable();
    Ok(Some(ids))
}

pub(super) fn ordered_domain(
    connection: &Connection,
    table: &str,
    field: ValueRef<'_>,
    control: &StorageReadControl,
) -> Result<bool> {
    Ok(super::coverage::complete(connection, table, field)?
        && supported_domain(connection, table, field, control)?
        && scalar_domain(connection, table, field, control)?)
}

pub(super) struct Position {
    pub key: BudgetedVec<u8>,
    pub id: i64,
}

struct Interval<'a> {
    low: &'a Bound<BudgetedVec<u8>>,
    high: &'a Bound<BudgetedVec<u8>>,
    descending: bool,
    after: Option<&'a Position>,
}

impl Interval<'_> {
    /// Seek directly to the next (key, identity) pair. Do not keep a statement or connection borrowed across document reads.
    fn visit(
        &self,
        connection: &Connection,
        table: &str,
        field: ValueRef<'_>,
        control: &StorageReadControl,
        visit: &mut dyn FnMut(DocId, &[u8]) -> Result<bool>,
    ) -> Result<()> {
        let direction = if self.descending { "DESC" } else { "ASC" };
        let mut sql = String::from("SELECT doc_id, equality_key FROM _btree_equality_keys WHERE table_name = ? AND field = ?");
        let mut bindings = vec![ValueRef::Text(table.as_bytes()), field];
        for (end, lower) in [(self.low, true), (self.high, false)] {
            if let Some(position) = self.after.filter(|_| lower != self.descending) {
                sql.push_str(" AND ");
                sql.push_str(if lower {
                    "(equality_key, doc_id) > (?, ?)"
                } else {
                    "(equality_key, doc_id) < (?, ?)"
                });
                bindings.push(ValueRef::Blob(&position.key));
                bindings.push(ValueRef::Integer(position.id));
            } else {
                let (op, key) = match (lower, end) {
                    (_, Bound::Unbounded) => continue,
                    (true, Bound::Included(key)) => (">=", key),
                    (true, Bound::Excluded(key)) => (">", key),
                    (false, Bound::Included(key)) => ("<=", key),
                    (false, Bound::Excluded(key)) => ("<", key),
                };
                sql.push_str(" AND equality_key ");
                sql.push_str(op);
                sql.push_str(" ?");
                bindings.push(ValueRef::Blob(key));
            }
        }
        let mut statement = connection.prepare_cached(&format!(
            "{sql} ORDER BY equality_key {direction}, doc_id {direction}"
        ))?;
        control.check()?;
        let mut rows = statement.query(rusqlite::params_from_iter(
            bindings.into_iter().map(ToSqlOutput::Borrowed),
        ))?;
        while let Some(row) = rows.next()? {
            control.check()?;
            if !visit(
                decode_doc_id(row.get(0)?)?,
                row.get_ref(1)?.as_blob().map_err(|_| {
                    super::SQLiteError::StorageBackend("invalid ordered index key".into())
                })?,
            )? {
                break;
            }
        }
        drop(rows);
        #[cfg(test)]
        PROBE_VM_STEPS.set(
            PROBE_VM_STEPS.get()
                + statement.reset_status(rusqlite::StatementStatus::VmStep) as usize,
        );
        Ok(())
    }
}

pub(super) struct Page<'a> {
    pub descending: bool,
    pub position: &'a mut Option<Position>,
    pub demand: usize,
}

impl IndexProbe {
    pub(super) fn page(
        &self,
        connection: &Connection,
        table: &str,
        field: ValueRef<'_>,
        control: &StorageReadControl,
        page: Page<'_>,
    ) -> Result<Vec<DocId>> {
        let Page {
            descending,
            position,
            demand,
        } = page;
        let Keys::Between(low, high) = &self.keys else {
            return Err(super::SQLiteError::StorageBackend(
                "expected a scalar interval".into(),
            ));
        };
        let mut next = None;
        let mut ids = BudgetedVec::new(control.memory());
        Interval {
            low,
            high,
            descending,
            after: position.as_ref(),
        }
        .visit(connection, table, field, control, &mut |id, key| {
            ids.push(id)?;
            if ids.len() == demand {
                let mut bytes = BudgetedVec::new(control.memory());
                bytes.extend_from_slice(key)?;
                next = Some(Position {
                    key: bytes,
                    id: super::encode_doc_id(id)?,
                });
                return Ok(false);
            }
            Ok(true)
        })?;
        *position = next;
        Ok(ids.into_parts().0)
    }
}

/// Finish the provider-owned workspace before handing the caller its ordinary result buffer.
pub(crate) fn into_ids(mut ids: BudgetedVec<DocId>) -> Vec<DocId> {
    ids.sort_unstable();
    let mut retained = 0;
    for index in 0..ids.len() {
        if retained == 0 || ids[index] != ids[retained - 1] {
            ids[retained] = ids[index];
            retained += 1;
        }
    }
    ids.truncate(retained);
    ids.into_parts().0
}

/// Whether every key of the index is the key of a scalar. The keys of rows and bit strings follow those of every scalar, so this is one seek.
fn scalar_domain(
    connection: &Connection,
    table: &str,
    field: ValueRef<'_>,
    control: &StorageReadControl,
) -> Result<bool> {
    control.check()?;
    let mut statement = connection.prepare_cached("SELECT EXISTS(SELECT 1 FROM _btree_equality_keys WHERE table_name = ?1 AND field = ?2 AND equality_key >= ?3)")?;
    let found: bool = statement.query_row(
        params![
            table,
            ToSqlOutput::Borrowed(field),
            &super::order::AFTER_SCALARS[..]
        ],
        |row| row.get(0),
    )?;
    #[cfg(test)]
    PROBE_VM_STEPS.set(
        PROBE_VM_STEPS.get() + statement.reset_status(rusqlite::StatementStatus::VmStep) as usize,
    );
    Ok(!found)
}

/// Unsupported keys are indexed as SQL NULL. This check is one equality seek, independent of the number of scalar or composite values.
fn supported_domain(
    connection: &Connection,
    table: &str,
    field: ValueRef<'_>,
    control: &StorageReadControl,
) -> Result<bool> {
    control.check()?;
    let mut statement = connection.prepare_cached("SELECT EXISTS(SELECT 1 FROM _btree_equality_keys WHERE table_name = ?1 AND field = ?2 AND equality_key IS NULL)")?;
    let found: bool = statement.query_row(params![table, ToSqlOutput::Borrowed(field)], |row| {
        row.get(0)
    })?;
    #[cfg(test)]
    PROBE_VM_STEPS.set(
        PROBE_VM_STEPS.get() + statement.reset_status(rusqlite::StatementStatus::VmStep) as usize,
    );
    Ok(!found)
}

#[cfg(test)]
mod tests;
