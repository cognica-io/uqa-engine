//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL reference names with transient parser origins, independent of name identity.

use std::{
    borrow::Borrow,
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    ops::{Deref, DerefMut},
};

/// A reference's name and optional one-based character position. Identity, ordering, hashing, debug rendering and serialization depend only on the name; serialized expressions never retain an earlier client's SQL position.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct PositionedName<N> {
    name: String,
    #[serde(skip)]
    position: Option<u32>,
    // Keep the written qualification through both ordinary column and
    // SQL parameter resolution, including errors governed by expression kind.
    #[serde(skip)]
    namespace: N,
}

/// A column may retain a written schema or an unresolved qualification error.
/// Binding must check whether a column is legal before looking up its range.
#[derive(Clone, Default)]
pub enum ColumnQualification {
    #[default]
    Local,
    Schema(String),
    External(String),
    Excess(String),
}
pub type ReferenceName = PositionedName<ColumnQualification>;
/// Calls already carry their complete qualified name in a single string.
pub type CallName = PositionedName<()>;

/// The relation as written in FROM. Its location points to the first token of the range variable, even with an explicit schema or alias.
pub type TableQualifier = PositionedName<()>;

impl ReferenceName {
    pub fn take_namespace(&mut self) -> Option<String> {
        match std::mem::take(&mut self.namespace) {
            ColumnQualification::Local => None,
            ColumnQualification::Schema(schema) => Some(schema),
            _ => unreachable!("only a resolved range can be selected"),
        }
    }

    pub fn with_qualification(mut self, qualification: ColumnQualification) -> Self {
        self.namespace = qualification;
        self
    }

    pub fn qualification_text(&self) -> Option<&String> {
        use ColumnQualification as Q;
        match &self.namespace {
            Q::Local => None,
            Q::Schema(text) | Q::External(text) | Q::Excess(text) => Some(text),
        }
    }

    /// Reuse the parsed discriminator with storage owned by the new plan.
    pub fn copied(&self, name: String, qualification: Option<String>) -> Self {
        use ColumnQualification as Q;
        let namespace = match (&self.namespace, qualification) {
            (Q::Local, None) => Q::Local,
            (Q::Schema(_), Some(text)) => Q::Schema(text),
            (Q::External(_), Some(text)) => Q::External(text),
            (Q::Excess(_), Some(text)) => Q::Excess(text),
            _ => unreachable!("qualification storage matches its source"),
        };
        Self {
            name,
            position: self.position,
            namespace,
        }
    }

    pub fn namespace(&self) -> Result<Option<&str>, crate::SQLError> {
        use ColumnQualification as Q;
        let error = match &self.namespace {
            Q::Local => return Ok(None),
            Q::Schema(schema) => return Ok(Some(schema)),
            Q::External(reference) => crate::SQLError::cross_database(reference),
            Q::Excess(reference) => crate::SQLError::improper_qualification(reference),
        };
        Err(error.at_position(self.position))
    }
}

impl TableQualifier {
    pub fn copied(&self, value: String) -> Self {
        Self::from(value).with_position(self.position())
    }
}

impl<N> PositionedName<N> {
    #[must_use]
    pub fn with_position(mut self, position: Option<u32>) -> Self {
        self.position = position.filter(|position| *position != 0);
        self
    }

    pub fn set_position(&mut self, position: Option<u32>) {
        self.position = position.filter(|position| *position != 0);
    }

    #[must_use]
    pub const fn position(&self) -> Option<u32> {
        self.position
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.name
    }

    /// Replace a bound name while preserving the reference's original source position.
    pub fn rename(&mut self, name: &str) {
        name.clone_into(&mut self.name);
    }
}

impl<N: Default> From<String> for PositionedName<N> {
    fn from(name: String) -> Self {
        Self {
            name,
            position: None,
            namespace: N::default(),
        }
    }
}
impl<N: Default> From<&str> for PositionedName<N> {
    fn from(name: &str) -> Self {
        name.to_owned().into()
    }
}
impl<N: Default> From<&String> for PositionedName<N> {
    fn from(name: &String) -> Self {
        name.clone().into()
    }
}
impl<N: Clone> From<&PositionedName<N>> for PositionedName<N> {
    fn from(name: &PositionedName<N>) -> Self {
        name.clone()
    }
}
impl<N> From<PositionedName<N>> for String {
    fn from(name: PositionedName<N>) -> Self {
        name.name
    }
}
impl<N> From<&PositionedName<N>> for String {
    fn from(name: &PositionedName<N>) -> Self {
        name.name.clone()
    }
}
impl<N> Deref for PositionedName<N> {
    type Target = String;
    fn deref(&self) -> &String {
        &self.name
    }
}
impl<N> DerefMut for PositionedName<N> {
    fn deref_mut(&mut self) -> &mut String {
        &mut self.name
    }
}
impl<N> AsRef<str> for PositionedName<N> {
    fn as_ref(&self) -> &str {
        &self.name
    }
}
impl<N> Borrow<str> for PositionedName<N> {
    fn borrow(&self) -> &str {
        &self.name
    }
}
impl<N> fmt::Display for PositionedName<N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.name.fmt(formatter)
    }
}
impl<N> fmt::Debug for PositionedName<N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.name, formatter)
    }
}
impl<N> PartialEq for PositionedName<N> {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}
impl<N> Eq for PositionedName<N> {}
impl<N> PartialOrd for PositionedName<N> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl<N> Ord for PositionedName<N> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.name.cmp(&other.name)
    }
}
impl<N> Hash for PositionedName<N> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}
impl<N> PartialEq<String> for PositionedName<N> {
    fn eq(&self, other: &String) -> bool {
        self.name == *other
    }
}
impl<N> PartialEq<PositionedName<N>> for String {
    fn eq(&self, other: &PositionedName<N>) -> bool {
        *self == other.name
    }
}
impl<N> PartialEq<str> for PositionedName<N> {
    fn eq(&self, other: &str) -> bool {
        self.name == other
    }
}
impl<N> PartialEq<&str> for PositionedName<N> {
    fn eq(&self, other: &&str) -> bool {
        self.name == *other
    }
}
impl<N> PartialEq<PositionedName<N>> for str {
    fn eq(&self, other: &PositionedName<N>) -> bool {
        self == other.name
    }
}

impl uqa_core::memory::ObserveAllocations for ReferenceName {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.name)?;
        if let Some(raw) = self.qualification_text() {
            observer.child(raw)?;
        }
        Ok(())
    }
}

impl uqa_core::memory::ObserveAllocations for CallName {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::ReferenceName;
    use std::collections::{BTreeSet, HashSet};

    #[test]
    fn diagnostic_origin_is_not_name_identity_or_persistent_state() {
        let first = ReferenceName::from("Column").with_position(Some(12));
        let second = ReferenceName::from("Column").with_position(Some(41));
        assert_eq!(first, second);
        assert_eq!(HashSet::from([first.clone(), second.clone()]).len(), 1);
        assert_eq!(BTreeSet::from([first.clone(), second]).len(), 1);
        assert_eq!(format!("{first:?}"), format!("{:?}", "Column"));
        let encoded = serde_json::to_string(&first).unwrap();
        assert_eq!(encoded, serde_json::to_string("Column").unwrap());
        let restored: ReferenceName = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored, first);
        assert_eq!(restored.position(), None);
        let mut renamed = first;
        renamed.rename("bound_column");
        assert_eq!(renamed, "bound_column");
        assert_eq!(renamed.position(), Some(12));
    }
}
