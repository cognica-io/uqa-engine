//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Current database authority retains generic marker selection, native fields and original role order.

use super::{DatabaseAuthority, DATABASE_SECURITY_METADATA_KEY};
use crate::catalog::type_records::marker;
use std::sync::Arc;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{Budgeted, MemoryBudget, ProductionControl},
};
use uqa_sql::{
    catalog::{
        roles::RoleDefinitions,
        security::{
            database::stored::{adopt, StoredSecurity},
            projected_input::ScalarProtocol,
        },
    },
    SQLError,
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
    StorageBackendError, StorageBackendResult,
};

pub struct DatabaseCatalogInput {
    input: ImageDecoder<DatabaseAuthority, StorageBackendError>,
}
impl DatabaseCatalogInput {
    /// Reconstruct current authority inside the caller's selected catalog transaction. Initial legacy migration and ordinary refresh retain their existing owners.
    pub fn new(
        catalog: Arc<dyn CatalogFacade>,
        roles: RoleDefinitions,
        limits: CatalogInputLimits,
        mutations: &MemoryBudget,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Self::read(catalog, Some(roles), limits, mutations, control)
    }

    /// Historical catalog rows keep the OIDs of roles that may since have been dropped. The SQL projection resolves their display names at read time.
    pub(super) fn historical_tuple(
        catalog: Arc<dyn CatalogFacade>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Self::read(catalog, None, limits, control.memory(), control)
    }

    fn read(
        catalog: Arc<dyn CatalogFacade>,
        restoration_roles: Option<RoleDefinitions>,
        limits: CatalogInputLimits,
        mutations: &MemoryBudget,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        control.check()?;
        limits.validate()?;
        let retained = control.clone();
        let mutations = mutations.clone();
        let input = ImageDecoder::new(
            control.memory(),
            control.cancellation(),
            |mut reader| async move {
                let mut work = reader.input();
                let production = ProductionControl::new(
                    retained.memory(),
                    retained.cancellation(),
                    work.cancellation,
                );
                work.checkpoint().await?;
                let json = catalog.get_metadata_with_control(
                    DATABASE_SECURITY_METADATA_KEY,
                    limits,
                    &retained,
                )?;
                let json = json.ok_or_else(migration)?;
                let marker =
                    marker::field_from(&json, "database_security_format", &production, &mut work)
                        .await?;
                if !marker.present {
                    return Err(migration());
                }
                work.checkpoint().await?;
                let stored = StoredSecurity::from_stored_value_json(
                    &json,
                    scalar_protocol(&production)?,
                    &production,
                )
                .map_err(decode_error)?
                .into_budgeted()
                .unwrap_or_else(|_| unreachable!("database authority input is admitted"));
                super::persistence::require_version(stored.database_security_format)?;
                if let Some(roles) = &restoration_roles {
                    stored
                        .security
                        .validate_from_input(roles, &production, &mut work)
                        .await
                        .map_err(sql_error)?;
                }
                let (stored, memory) = stored.into_parts();
                let value = adopt(
                    Budgeted::new(stored.security, memory),
                    &mutations,
                    retained.cancellation(),
                )
                .map_err(sql_error)?;
                production.check()?;
                Ok(value.with_login_event_flag(stored.has_login_event_triggers))
            },
        )?;
        Ok(Self { input })
    }

    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<DatabaseAuthority>> {
        self.input
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}
pub(super) fn scalar_protocol(
    control: &ProductionControl<'_>,
) -> StorageBackendResult<ScalarProtocol> {
    let keys = marker::protocol::keys(control)?;
    Ok(ScalarProtocol {
        number: keys.number,
        raw: keys.raw,
    })
}

fn migration() -> StorageBackendError {
    StorageBackendError::Other("database security requires initial catalog migration".into())
}
fn decode_error(error: SQLError) -> StorageBackendError {
    match error {
        SQLError::Internal(message) => {
            StorageBackendError::Serde(<serde_json::Error as serde::de::Error>::custom(message))
        }
        error => sql_error(error),
    }
}
fn sql_error(error: SQLError) -> StorageBackendError {
    match error {
        SQLError::Internal(message) => StorageBackendError::Other(message),
        SQLError::Cancelled(error) => error.into(),
        error => StorageBackendError::backend("database authority restoration", error),
    }
}

#[cfg(test)]
mod tests;
