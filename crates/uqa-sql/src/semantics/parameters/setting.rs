//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One parameter's value in a session, as `pg_settings` and `SHOW ALL` report it.

use super::definition::ParameterDefinition;

/// A parameter's value in a session, with the value `RESET` restores and where the current value came from.
#[derive(Clone, Debug)]
pub struct ParameterSetting {
    pub definition: &'static ParameterDefinition,
    /// The setting in base units, as `pg_settings.setting` reports it.
    pub setting: String,
    /// The setting `RESET` restores, as `pg_settings.reset_val` reports it.
    pub reset_setting: String,
    /// Origin of the current value, as reported by `pg_settings.source`.
    pub source: &'static str,
}

impl ParameterSetting {
    /// Whether EXPLAIN reports this effective value, independently of its session or transaction-local origin.
    pub fn is_explain_setting(&self) -> bool {
        self.definition
            .has_flag(super::definition::ParameterFlags::EXPLAIN)
            && self.setting != self.definition.boot_setting()
    }

    /// The setting as `SHOW` reports it.
    pub fn shown(&self) -> String {
        super::value::show_setting(self.definition, &self.setting)
    }
}

/// Assign one named default in its original position, or append its first assignment.
pub fn set_stored_value(entries: &mut Vec<(String, String)>, name: String, value: String) {
    if let Some((_, existing)) = entries
        .iter_mut()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
    {
        *existing = value;
    } else {
        entries.push((name, value));
    }
}

pub fn remove_stored_value(entries: &mut Vec<(String, String)>, name: &str) {
    entries.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
}
