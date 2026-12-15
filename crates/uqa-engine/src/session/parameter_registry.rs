//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The configuration state of a session that transactions do not restore.

use uqa_core::memory::{AllocationObserver, ObserveAllocations, OwnedMap, OwnedSet};
use uqa_core::ValueRetentionError;
use uqa_sql::semantics::names::lowercase_name_with_control;

/// Source reported in `pg_settings` for a setting installed at login.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupSource {
    Server,
    Global,
    Database,
    User,
    DatabaseUser,
    Client,
}

impl StartupSource {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Server => "command line",
            Self::Global => "global",
            Self::Database => "database",
            Self::User => "user",
            Self::DatabaseUser => "database user",
            Self::Client => "client",
        }
    }
}

/// What a session's transactions leave in place: the custom parameters it has created, which `PostgreSQL` keeps as placeholders for the life of the session even when the transaction that created one rolls back; the libraries it has loaded, which define their parameters and reserve their prefixes; and the database, role and client settings installed at login, which `RESET` restores.
#[derive(Default)]
pub(crate) struct SessionParameterRegistry {
    /// Lowercase name to the name as the session first spelled it.
    placeholders: OwnedMap<String, String>,
    libraries: OwnedSet<&'static str>,
    /// Effective login settings under lowercase parameter names.
    startup_settings: OwnedMap<String, (String, StartupSource)>,
}

impl ObserveAllocations for StartupSource {
    fn observe_allocations<'a>(
        &'a self,
        _: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        Ok(())
    }
}

impl ObserveAllocations for SessionParameterRegistry {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        let Self {
            placeholders,
            libraries,
            startup_settings,
        } = self;
        observer.child(placeholders)?;
        observer.child(libraries)?;
        observer.child(startup_settings)
    }
}

impl SessionParameterRegistry {
    /// The name a placeholder was created with.
    pub(crate) fn placeholder(&self, name: &str) -> Option<&str> {
        self.placeholders
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub(crate) fn placeholder_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<&str>, uqa_core::ValueRetentionError> {
        let key = lowercase_name_with_control(name, control)?;
        Ok(self.placeholders.get(key.as_str()).map(String::as_str))
    }

    pub(crate) fn add_placeholder(&mut self, name: &str) {
        let key = name.to_ascii_lowercase();
        if !self.placeholders.contains_key(&key) {
            self.placeholders.insert(key, name.to_owned());
        }
    }

    pub(crate) fn remove_placeholder(&mut self, name: &str) {
        self.placeholders.remove(&name.to_ascii_lowercase());
    }

    /// The placeholders whose first component is `prefix`, by the names they were created with.
    pub(crate) fn placeholders_with_prefix(&self, prefix: &str) -> Vec<String> {
        self.placeholders
            .values()
            .filter(|name| {
                name.split_once('.')
                    .is_some_and(|(component, _)| component == prefix)
            })
            .cloned()
            .collect()
    }

    pub(crate) fn library_loaded(&self, library: &str) -> bool {
        self.libraries.contains(library)
    }

    /// Mark `library` loaded; `false` when the session had already loaded it.
    pub(crate) fn load_library(&mut self, library: &'static str) -> bool {
        self.libraries.insert(library)
    }

    /// The prefixes that loaded libraries reserve for their own parameters.
    pub(crate) fn reserved_prefixes(&self) -> impl Iterator<Item = &str> + '_ {
        self.libraries.iter().copied()
    }

    pub(crate) fn startup_setting(&self, name: &str) -> Option<(&str, StartupSource)> {
        self.startup_settings
            .get(&name.to_ascii_lowercase())
            .map(|(setting, source)| (setting.as_str(), *source))
    }

    pub(crate) fn startup_setting_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<&str>, uqa_core::ValueRetentionError> {
        let key = lowercase_name_with_control(name, control)?;
        Ok(self
            .startup_settings
            .get(key.as_str())
            .map(|(setting, _)| setting.as_str()))
    }

    pub(crate) fn set_startup_setting(&mut self, name: &str, value: String, source: StartupSource) {
        self.startup_settings
            .insert(name.to_ascii_lowercase(), (value, source));
    }

    pub(crate) fn take_startup_setting(&mut self, name: &str) -> Option<(String, StartupSource)> {
        self.startup_settings.remove(&name.to_ascii_lowercase())
    }
}
