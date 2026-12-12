//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Server configuration records shared by the catalog views and their functions.

use super::lock_observation::fields::{record, Fields};
use crate::ColumnType;
use std::sync::Arc;
use uqa_core::Value;

mod authentication;
mod build;
mod files;
mod settings;
#[cfg(test)]
mod tests;
pub use build::ServerInstallation;
pub(super) use build::BUILD_ROWS;
pub use files::ServerConfigurationFiles;

/// A host publishes the whole configuration together. Readers retain the observed revision.
pub struct ServerConfiguration {
    build: Arc<[Vec<Value>]>,
    settings: settings::Settings,
    hba: Arc<[Vec<Value>]>,
    ident: Arc<[Vec<Value>]>,
}

impl ServerConfiguration {
    pub fn new(installation: &ServerInstallation) -> Self {
        Self {
            build: installation.rows(),
            settings: settings::Settings::default(),
            hba: Arc::default(),
            ident: Arc::default(),
        }
    }

    /// Observe all files in one snapshot. A missing root is a host error. Invalid file entries
    /// remain visible as catalog records with diagnostics.
    pub fn from_files(
        installation: &ServerInstallation,
        files: &ServerConfigurationFiles,
    ) -> std::io::Result<Self> {
        Ok(Self {
            build: installation.rows(),
            settings: settings::rows(files)?,
            hba: authentication::FileKind::HBA.rows(files)?,
            ident: authentication::FileKind::Ident.rows(files)?,
        })
    }

    /// Resolve references to roles against the catalog of the observing session.
    pub fn rows(
        &self,
        view: ConfigurationView,
        role_exists: impl Fn(&str) -> bool,
    ) -> ConfigurationRecords {
        let records = Arc::clone(match view {
            ConfigurationView::Build => &self.build,
            ConfigurationView::FileSettings => &self.settings.records,
            ConfigurationView::HBAFileRules => &self.hba,
            ConfigurationView::IdentFileMappings => &self.ident,
        });
        let mut rejected = std::collections::BTreeMap::new();
        if view == ConfigurationView::FileSettings {
            for row in &self.settings.roles {
                if !role_exists(&row.role) {
                    rejected.insert(row.index, Arc::clone(&row.rejected));
                }
            }
        }
        ConfigurationRecords { records, rejected }
    }
}

pub struct ConfigurationRecords {
    records: Arc<[Vec<Value>]>,
    rejected: std::collections::BTreeMap<usize, Arc<[Value]>>,
}

impl ConfigurationRecords {
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &[Value]> {
        self.indices().map(|i| &self[i])
    }

    pub fn indices(&self) -> std::ops::Range<usize> {
        0..self.records.len()
    }
}

impl std::ops::Index<usize> for ConfigurationRecords {
    type Output = [Value];
    fn index(&self, index: usize) -> &Self::Output {
        self.rejected
            .get(&index)
            .map_or_else(|| self.records[index].as_slice(), AsRef::as_ref)
    }
}

impl Default for ServerConfiguration {
    fn default() -> Self {
        Self::new(&ServerInstallation::default())
    }
}

/// The embedded engine observes build metadata and any configuration files supplied by its host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigurationView {
    Build,
    FileSettings,
    HBAFileRules,
    IdentFileMappings,
}

pub type ConfigurationFields = Fields<fn() -> &'static [ColumnType]>;

impl ConfigurationView {
    pub const fn fields(self) -> &'static ConfigurationFields {
        match self {
            Self::Build => &BUILD,
            Self::FileSettings => &SETTINGS,
            Self::HBAFileRules => &HBA,
            Self::IdentFileMappings => &IDENT,
        }
    }

    pub const fn alias(self) -> &'static str {
        match self {
            Self::Build => BUILD.routine.name,
            Self::FileSettings | Self::HBAFileRules | Self::IdentFileMappings => "a",
        }
    }
}

const BUILD: ConfigurationFields = record!(from_oids 3400, "pg_config";
    "name" => Text, "setting" => Text,
);

const SETTINGS: ConfigurationFields = record!(from_oids 3329, "pg_show_all_file_settings";
    "sourcefile" => Text, "sourceline" => Int4, "seqno" => Int4, "name" => Text,
    "setting" => Text, "applied" => Bool, "error" => Text,
);

const HBA: ConfigurationFields = record!(from_oids 3401, "pg_hba_file_rules";
    "rule_number" => Int4, "file_name" => Text, "line_number" => Int4, "type" => Text,
    "database" => TextArray, "user_name" => TextArray, "address" => Text, "netmask" => Text,
    "auth_method" => Text, "options" => TextArray, "error" => Text,
);

const IDENT: ConfigurationFields = record!(from_oids 6250, "pg_ident_file_mappings";
    "map_number" => Int4, "file_name" => Text, "line_number" => Int4, "map_name" => Text,
    "sys_name" => Text, "pg_username" => Text, "error" => Text,
);
