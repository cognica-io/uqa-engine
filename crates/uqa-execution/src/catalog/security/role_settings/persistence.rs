//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::catalog::text_records;
use std::sync::Arc;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::roles::{
        settings::{RoleSettingKey, RoleSettingValues, RoleSettings},
        RoleDefinitions, RoleIdentity,
    },
    SQLError,
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
    StorageBackendError, StorageBackendResult,
};

const PREFIX: &str = "uqa.role_setting.v1:";

fn metadata_key(key: &RoleSettingKey) -> String {
    format!(
        "{PREFIX}{}:{}",
        key.database,
        key.role.map_or(0, |role| role.oid)
    )
}

#[derive(serde::Serialize)]
struct Stored<'a> {
    database: u32,
    role: Option<RoleIdentity>,
    settings: &'a RoleSettingValues,
}

pub(super) fn write(
    catalog: &dyn CatalogFacade,
    key: RoleSettingKey,
    settings: Option<&RoleSettingValues>,
) -> Result<(), SQLError> {
    let name = metadata_key(&key);
    let change = if let Some(settings) = settings {
        let record = Stored {
            database: key.database,
            role: key.role,
            settings,
        };
        let text = serde_json::to_string(&record)
            .map_err(|error| SQLError::Internal(format!("serialize role settings: {error}")))?;
        catalog.set_metadata(&name, &text)
    } else {
        catalog.delete_metadata(&name)
    };
    change.map_err(|error| uqa_sql::catalog::errors::storage_error("persist role settings", &error))
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &RoleSettings,
    committed: &RoleSettings,
) -> StorageBackendResult<RoleSettings> {
    text_records::merge_private(catalog, current, committed, "role settings", metadata_key)
}

fn read(
    registry: &mut RoleSettings,
    roles: &RoleDefinitions,
    name: &str,
    text: &str,
    control: &ProductionControl<'_>,
) -> StorageBackendResult<()> {
    let key = registry
        .read_stored(text, roles, control)
        .map_err(|error| StorageBackendError::backend("role settings", error))?;
    if name != metadata_key(&key) {
        return Err(StorageBackendError::Other(
            "invalid role setting metadata key".into(),
        ));
    }
    Ok(())
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    roles: &RoleDefinitions,
    memory: &MemoryBudget,
) -> StorageBackendResult<RoleSettings> {
    let token = CancellationToken::new();
    let control = ProductionControl::new(memory, &token, &token);
    let mut registry = RoleSettings::with_budget(memory);
    for (name, value) in catalog.metadata_with_prefix(PREFIX)? {
        read(&mut registry, roles, &name, &value, &control)?;
    }
    Ok(registry)
}

pub struct RoleSettingsInput(ImageDecoder<RoleSettings, StorageBackendError>);
impl RoleSettingsInput {
    pub fn new(
        catalog: Arc<dyn CatalogFacade>,
        roles: RoleDefinitions,
        limits: CatalogInputLimits,
        mutations: &MemoryBudget,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let mutations = mutations.clone();
        Ok(Self(text_records::decode_rows(
            catalog,
            PREFIX,
            limits,
            control,
            RoleSettings::with_budget(control.memory()),
            move |registry, row, control| read(registry, &roles, &row.name, &row.value, control),
            move |registry| registry.into_mutation_budget(&mutations),
        )?))
    }
    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<RoleSettings>> {
        self.0
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}
