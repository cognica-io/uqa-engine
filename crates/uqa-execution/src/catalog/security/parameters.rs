//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parameter privilege rows in the session's catalog transaction.

use crate::catalog::text_records;
use std::sync::Arc;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{BudgetedMap, MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::{
        roles::RoleDefinitions,
        security::{
            authority::AuthorityCatalog,
            parameters::{ParameterGrants, ParameterPermissions},
        },
    },
    SQLError,
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
    StorageBackendError, StorageBackendResult,
};

const PREFIX: &str = "uqa.parameter_acl.v1:";

fn metadata_key(parameter: &str) -> String {
    format!("{PREFIX}{parameter}")
}

pub fn persist(
    catalog: &dyn CatalogFacade,
    parameter: &str,
    row: Option<&ParameterPermissions>,
) -> Result<(), SQLError> {
    let key = metadata_key(parameter);
    match row {
        None => catalog.delete_metadata(&key),
        Some(row) => {
            let text = serde_json::to_string(row)
                .map_err(|error| SQLError::Internal(format!("serialize parameter ACL: {error}")))?;
            catalog.set_metadata(&key, &text)
        }
    }
    .map_err(|error| uqa_sql::catalog::errors::storage_error("persist parameter ACL", &error))
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &ParameterGrants,
    committed: &ParameterGrants,
) -> StorageBackendResult<ParameterGrants> {
    text_records::merge_private(catalog, current, committed, "parameter ACL", |name| {
        metadata_key(name)
    })
}

struct Decoder {
    grants: ParameterGrants,
    oids: BudgetedMap<u32, ()>,
}

impl Decoder {
    fn new(memory: &MemoryBudget) -> Self {
        Self {
            grants: ParameterGrants::with_budget(memory),
            oids: BudgetedMap::new(memory),
        }
    }

    fn entry(
        &mut self,
        key: &str,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> StorageBackendResult<()> {
        let parameter = key
            .strip_prefix(PREFIX)
            .ok_or_else(|| StorageBackendError::Other("invalid parameter ACL key".into()))?;
        let oid = self
            .grants
            .read_stored(parameter, text, control)
            .map_err(|error| StorageBackendError::backend("parameter ACL", error))?;
        if self.oids.insert(oid, ())?.is_some() {
            return Err(StorageBackendError::Other(
                "duplicate parameter ACL OID".into(),
            ));
        }
        Ok(())
    }
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    roles: &RoleDefinitions,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<ParameterGrants> {
    let control = ProductionControl::new(memory, cancellation, cancellation);
    control.check()?;
    let mut decoder = Decoder::new(memory);
    for (key, text) in catalog.metadata_with_prefix(PREFIX)? {
        decoder.entry(&key, &text, &control)?;
    }
    if !decoder.grants.is_empty() {
        AuthorityCatalog::new(roles, memory, cancellation)
            .and_then(|authority| authority.parameter_grants(&decoder.grants))
            .map_err(|error| StorageBackendError::backend("parameter ACL authority", error))?;
    }
    Ok(decoder.grants)
}

pub struct ParameterGrantInput(ImageDecoder<ParameterGrants, StorageBackendError>);

impl ParameterGrantInput {
    pub fn new(
        catalog: Arc<dyn CatalogFacade>,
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
            Decoder::new(control.memory()),
            |decoder, row, production| decoder.entry(&row.name, &row.value, production),
            move |decoder| decoder.grants.into_mutation_budget(&mutations),
        )?))
    }

    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<ParameterGrants>> {
        self.0
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}

/// Session-owned parameter definitions and the transactional privilege generation.
pub trait ParameterGrantState {
    fn parameter_grants(&self) -> ParameterGrants;
    fn parameter_grants_write(&self) -> Box<dyn std::ops::DerefMut<Target = ParameterGrants> + '_>;
    fn check_parameter_grant_target(&self, name: &str) -> Result<(), SQLError>;
    fn parameter_grant_control(&self) -> Result<StorageReadControl, SQLError>;
}
