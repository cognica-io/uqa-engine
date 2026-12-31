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
pub struct PositionedName<N, T = String> {
    name: T,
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
/// A fixed-length spelling leaves space for the diagnostic origin in the size of a String. The largest call variant determines the size of every syntax and scalar expression, including literals.
pub type CallName = PositionedName<(), Box<str>>;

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

impl From<Box<str>> for CallName {
    fn from(name: Box<str>) -> Self {
        Self {
            name,
            position: None,
            namespace: (),
        }
    }
}

impl CallName {
    /// Borrow the allocation as a mutable string for interfaces that can change its length. Restore the spelling even when catalog traversal exits early.
    pub fn edit(&mut self) -> impl DerefMut<Target = String> + '_ {
        struct Edit<'a> {
            slot: &'a mut Box<str>,
            spelling: String,
        }
        impl Deref for Edit<'_> {
            type Target = String;
            fn deref(&self) -> &String {
                &self.spelling
            }
        }
        impl DerefMut for Edit<'_> {
            fn deref_mut(&mut self) -> &mut String {
                &mut self.spelling
            }
        }
        impl Drop for Edit<'_> {
            fn drop(&mut self) {
                *self.slot = std::mem::take(&mut self.spelling).into_boxed_str();
            }
        }
        let text = std::mem::take(&mut self.name).into_string();
        Edit {
            slot: &mut self.name,
            spelling: text,
        }
    }
}

impl<T: AsRef<str> + From<String>> PositionedName<(), T> {
    pub fn copied(&self, value: String) -> Self {
        Self::from(value).with_position(self.position())
    }
}

impl<N, T: AsRef<str>> PositionedName<N, T> {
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
        self.name.as_ref()
    }

    /// Replace a bound name while preserving the reference's original source position.
    pub fn rename(&mut self, name: &str)
    where
        T: for<'a> From<&'a str>,
    {
        self.name = name.into();
    }
}

impl<N: Default, T: From<String>> From<String> for PositionedName<N, T> {
    fn from(name: String) -> Self {
        Self {
            name: name.into(),
            position: None,
            namespace: N::default(),
        }
    }
}
impl<N: Default, T: From<String>> From<&str> for PositionedName<N, T> {
    fn from(name: &str) -> Self {
        name.to_owned().into()
    }
}
impl<N: Default, T: From<String>> From<&String> for PositionedName<N, T> {
    fn from(name: &String) -> Self {
        name.clone().into()
    }
}
impl<N: Clone, T: Clone> From<&PositionedName<N, T>> for PositionedName<N, T> {
    fn from(name: &PositionedName<N, T>) -> Self {
        name.clone()
    }
}
impl<N, T: Into<String>> From<PositionedName<N, T>> for String {
    fn from(name: PositionedName<N, T>) -> Self {
        name.name.into()
    }
}
impl<N, T: AsRef<str>> From<&PositionedName<N, T>> for String {
    fn from(name: &PositionedName<N, T>) -> Self {
        name.as_str().to_owned()
    }
}
impl<N, T: AsRef<str>> Deref for PositionedName<N, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.name
    }
}
impl<N, T: AsRef<str>> DerefMut for PositionedName<N, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.name
    }
}
impl<N, T: AsRef<str>> AsRef<str> for PositionedName<N, T> {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}
impl<N, T: AsRef<str>> Borrow<str> for PositionedName<N, T> {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}
impl<N, T: AsRef<str>> fmt::Display for PositionedName<N, T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_str().fmt(formatter)
    }
}
impl<N, T: AsRef<str>> fmt::Debug for PositionedName<N, T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), formatter)
    }
}
impl<N, T: AsRef<str>> PartialEq for PositionedName<N, T> {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}
impl<N, T: AsRef<str>> Eq for PositionedName<N, T> {}
impl<N, T: AsRef<str>> PartialOrd for PositionedName<N, T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl<N, T: AsRef<str>> Ord for PositionedName<N, T> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}
impl<N, T: AsRef<str>> Hash for PositionedName<N, T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}
impl<N, T: AsRef<str>> PartialEq<String> for PositionedName<N, T> {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other
    }
}
impl<N, T: AsRef<str>> PartialEq<PositionedName<N, T>> for String {
    fn eq(&self, other: &PositionedName<N, T>) -> bool {
        self == other.as_str()
    }
}
impl<N, T: AsRef<str>> PartialEq<str> for PositionedName<N, T> {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}
impl<N, T: AsRef<str>> PartialEq<&str> for PositionedName<N, T> {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}
impl<N, T: AsRef<str>> PartialEq<PositionedName<N, T>> for str {
    fn eq(&self, other: &PositionedName<N, T>) -> bool {
        self == other.as_str()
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

impl<T: uqa_core::memory::ObserveAllocations> uqa_core::memory::ObserveAllocations
    for PositionedName<(), T>
{
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::{CallName, ReferenceName};
    use std::collections::{BTreeSet, HashSet};

    #[test]
    fn call_edits_preserve_position_without_serializing_it() {
        let mut name = CallName::from("δοκιμή").with_position(Some(4));
        let before = name.as_ptr();
        assert_eq!(name.edit().as_ptr(), before);
        assert_eq!(name.as_ptr(), before);
        name.edit().insert_str(0, "schema.");
        assert_eq!(name, "schema.δοκιμή");
        assert_eq!(name.position(), Some(4));
        let encoded = serde_json::to_string(&name).unwrap();
        let stored: CallName = serde_json::from_str(&encoded).unwrap();
        assert_eq!(stored, name);
        assert_eq!(stored.position(), None);
        assert_eq!(String::from(stored), "schema.δοκιμή");
    }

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
