//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::query::cte::rows::CTERows;
use std::{borrow::Borrow, cmp::Ordering, sync::Arc};
use uqa_core::memory::{BudgetedMapIter, OwnedMap, Produced, ProductionControl};
use uqa_sql::SQLError;

#[derive(Clone)]
enum Name {
    Ordinary(String),
    Captured(Arc<Produced<String>>),
}
impl Name {
    fn value(&self) -> &String {
        match self {
            Self::Ordinary(value) => value,
            Self::Captured(value) => value,
        }
    }
}
impl Borrow<str> for Name {
    fn borrow(&self) -> &str {
        self.value()
    }
}
impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        self.value() == other.value()
    }
}
impl Eq for Name {}
impl PartialOrd for Name {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Name {
    fn cmp(&self, other: &Self) -> Ordering {
        self.value().cmp(other.value())
    }
}

/// Ordered lexical row bindings. Admitted keys retain their text through every shared name owner, while each exact map node releases its own allowance when removed.
#[derive(Clone, Default)]
pub struct CTERowsMap {
    rows: OwnedMap<Name, CTERows>,
}

impl CTERowsMap {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    pub fn get(&self, name: &str) -> Option<&CTERows> {
        self.rows.get(name)
    }
    pub(in crate::query::scope) fn get_name(
        &self,
        name: uqa_core::RelationName<'_>,
    ) -> Option<&CTERows> {
        self.rows
            .get_by(|key| name.cmp(&uqa_core::RelationName::decoded(key.value())))
    }
    pub fn get_mut(&mut self, name: &str) -> Option<&mut CTERows> {
        self.rows.get_mut(name)
    }
    pub fn contains_key(&self, name: &str) -> bool {
        self.rows.contains_key(name)
    }
    pub fn remove(&mut self, name: &str) -> Option<CTERows> {
        self.rows.remove(name)
    }
    pub fn clear(&mut self) {
        self.rows.clear();
    }
    pub fn iter(&self) -> CTERowsIter<'_> {
        CTERowsIter(self.rows.iter())
    }
    pub fn keys(&self) -> impl ExactSizeIterator<Item = &String> {
        self.iter().map(|(name, _)| name)
    }
    pub fn values(&self) -> impl ExactSizeIterator<Item = &CTERows> {
        self.iter().map(|(_, rows)| rows)
    }

    pub(in crate::query::scope) fn copy_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        control.check()?;
        let mut output = Self::new();
        for (name, rows) in self.rows.iter() {
            control.check()?;
            let name = match name {
                Name::Ordinary(name) => {
                    Name::Captured(control.copy_text(name)?.into_shared(control)?)
                }
                Name::Captured(name) => Name::Captured(Arc::clone(name)),
            };
            if let Some(budget) = control.budget() {
                output.rows.insert_budgeted(name, rows.clone(), budget)?;
            } else {
                output.rows.insert(name, rows.clone());
            }
        }
        Ok(output)
    }

    pub(in crate::query::scope) fn extract(&mut self, name: &str) -> Self {
        Self {
            rows: self.rows.extract(name),
        }
    }
    pub(in crate::query::scope) fn append(&mut self, rows: Self) {
        self.rows.append(rows.rows);
    }

    pub fn insert(&mut self, name: String, rows: CTERows) -> Option<CTERows> {
        if let Some(previous) = self.rows.get_mut(name.as_str()) {
            return Some(std::mem::replace(previous, rows));
        }
        self.rows.insert(Name::Ordinary(name), rows)
    }

    pub(in crate::query::scope) fn insert_with_control(
        &mut self,
        name: &str,
        rows: CTERows,
        control: &ProductionControl<'_>,
    ) -> Result<Option<CTERows>, SQLError> {
        control.check()?;
        if let Some(previous) = self.rows.get_mut(name) {
            return Ok(Some(std::mem::replace(previous, rows)));
        }
        let name = Name::Captured(control.copy_text(name)?.into_shared(control)?);
        Ok(if let Some(budget) = control.budget() {
            self.rows.insert_budgeted(name, rows, budget)?
        } else {
            self.rows.insert(name, rows)
        })
    }
}

impl Extend<(String, CTERows)> for CTERowsMap {
    fn extend<I: IntoIterator<Item = (String, CTERows)>>(&mut self, entries: I) {
        for (name, rows) in entries {
            self.insert(name, rows);
        }
    }
}
impl FromIterator<(String, CTERows)> for CTERowsMap {
    fn from_iter<I: IntoIterator<Item = (String, CTERows)>>(entries: I) -> Self {
        let mut map = Self::new();
        map.extend(entries);
        map
    }
}
impl std::ops::Index<&str> for CTERowsMap {
    type Output = CTERows;
    fn index(&self, name: &str) -> &Self::Output {
        self.get(name).expect("missing lexical row binding")
    }
}

pub struct CTERowsIter<'a>(BudgetedMapIter<'a, Name, CTERows>);
impl<'a> Iterator for CTERowsIter<'a> {
    type Item = (&'a String, &'a CTERows);
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(name, rows)| (name.value(), rows))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}
impl ExactSizeIterator for CTERowsIter<'_> {}
impl std::iter::FusedIterator for CTERowsIter<'_> {}
impl<'a> IntoIterator for &'a CTERowsMap {
    type Item = (&'a String, &'a CTERows);
    type IntoIter = CTERowsIter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
