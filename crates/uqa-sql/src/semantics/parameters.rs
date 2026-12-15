//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Configuration parameters: their definitions and values, and the lifetimes of SET, SET LOCAL and temporary function configuration over values the host retains.

use std::collections::BTreeMap;

pub mod arguments;
pub mod catalog;
pub mod custom;
pub mod datestyle;
pub mod definition;
pub mod explain;
pub mod identifier_list;
pub mod intervalstyle;
pub mod setting;
pub mod statistics;
pub(crate) mod timezone;
pub mod units;
pub mod value;

/// Parameter names use ASCII case folding for both lookup and ordering.
pub(crate) struct SettingName<'a>(pub(crate) &'a str);

impl PartialEq for SettingName<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(other.0)
    }
}
impl Eq for SettingName<'_> {}
impl PartialOrd for SettingName<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for SettingName<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .bytes()
            .map(|byte| byte.to_ascii_lowercase())
            .cmp(other.0.bytes().map(|byte| byte.to_ascii_lowercase()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParameterAssignment {
    Session,
    Local,
    Save,
}

#[derive(Clone, Copy, Debug)]
pub struct ParameterScope(usize);

/// Values remain owned by the host; SQL decides which assignment lifetime restores them.
#[derive(Clone)]
pub struct ParameterScopes<T> {
    transaction: BTreeMap<String, T>,
    functions: Vec<BTreeMap<String, T>>,
}

impl<T: uqa_core::memory::ObserveAllocations> uqa_core::memory::ObserveAllocations
    for ParameterScopes<T>
{
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.transaction)?;
        observer.child(&self.functions)
    }
}

impl<T> Default for ParameterScopes<T> {
    fn default() -> Self {
        Self {
            transaction: BTreeMap::new(),
            functions: Vec::new(),
        }
    }
}

impl<T> ParameterScopes<T> {
    /// A session assignment supersedes pending LOCAL and function configuration restoration for this parameter.
    pub fn session_assignment(&mut self, name: &str) {
        self.transaction.remove(name);
        for saved in &mut self.functions {
            saved.remove(name);
        }
    }

    pub fn enter_function(&mut self) -> ParameterScope {
        self.functions.push(BTreeMap::new());
        ParameterScope(self.functions.len())
    }

    pub fn leave_function(&mut self, scope: ParameterScope) -> BTreeMap<String, T> {
        assert_eq!(scope.0, self.functions.len(), "parameter scope order");
        self.functions.pop().expect("active parameter scope")
    }

    /// Record a successful assignment. An out-of-transaction LOCAL returns its immediate restoration value.
    pub fn assigned(
        &mut self,
        name: String,
        previous: T,
        action: ParameterAssignment,
        in_transaction: bool,
    ) -> Option<T> {
        match action {
            ParameterAssignment::Session => {
                self.session_assignment(&name);
            }
            ParameterAssignment::Local => {
                if self.functions.iter().any(|saved| saved.contains_key(&name)) {
                    return None;
                }
                if !in_transaction {
                    return Some(previous);
                }
                self.transaction.entry(name).or_insert(previous);
            }
            ParameterAssignment::Save => {
                self.functions
                    .last_mut()
                    .expect("function configuration requires a parameter scope")
                    .entry(name)
                    .or_insert(previous);
            }
        }
        None
    }

    pub fn finish_transaction(&mut self) -> BTreeMap<String, T> {
        std::mem::take(&mut self.transaction)
    }

    /// RESET ALL overrides ordinary settings while leaving both authorization parameters alone.
    pub fn reset_all(&mut self) {
        fn authorization(name: &str) -> bool {
            matches!(name, "role" | "session_authorization")
        }
        self.transaction.retain(|name, _| authorization(name));
        for saved in &mut self.functions {
            saved.retain(|name, _| authorization(name));
        }
    }
}

#[cfg(test)]
mod tests;
