//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Store one transform per type and language in the caller's catalog transaction.

use std::sync::Arc;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{BudgetedMap, MemoryBudget},
};
use uqa_sql::{
    catalog::transforms::{Transform, TransformKey, Transforms},
    SQLError,
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
    StorageBackendError, StorageBackendResult,
};

const PREFIX: &str = "uqa.transform.v1:";

fn metadata_key(key: TransformKey) -> String {
    format!("{PREFIX}{}:{}", key.type_oid, key.language_oid)
}

pub(super) fn write(
    catalog: &dyn CatalogFacade,
    key: TransformKey,
    durable: Option<Transform>,
) -> Result<(), SQLError> {
    let name = metadata_key(key);
    let change = match durable {
        Some(value) => {
            let fields = value.catalog_oids(key);
            let text = serde_json::to_string(&fields)
                .map_err(|error| SQLError::Internal(format!("serialize transform: {error}")))?;
            catalog.set_metadata(&name, &text)
        }
        None => catalog.delete_metadata(&name),
    };
    change.map_err(|error| uqa_sql::catalog::errors::storage_error("persist transform", &error))
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &Transforms,
    committed: &Transforms,
) -> StorageBackendResult<Transforms> {
    crate::catalog::text_records::merge_private(catalog, current, committed, "transform", |&key| {
        metadata_key(key)
    })
}

struct Decoder {
    registry: Transforms,
    oids: BudgetedMap<u32, ()>,
}

impl Decoder {
    fn new(memory: &MemoryBudget) -> Self {
        Self {
            registry: Transforms::with_budget(memory),
            oids: BudgetedMap::new(memory),
        }
    }

    fn entry(&mut self, name: &str, text: &str) -> StorageBackendResult<()> {
        // Five decimal u32 values, four commas and two brackets.
        if text.len() > 56 {
            return Err(StorageBackendError::Other(
                "invalid transform metadata length".into(),
            ));
        }
        let fields = serde_json::from_str::<[u32; 5]>(text)?;
        let (key, row) = Transform::from_durable_oids(fields)
            .ok_or_else(|| StorageBackendError::Other("invalid transform identifiers".into()))?;
        if name != metadata_key(key) || self.oids.insert(row.oid.get(), ())?.is_some() {
            return Err(StorageBackendError::Other(
                "invalid transform key or duplicate OID".into(),
            ));
        }
        self.registry
            .insert(key, row)
            .map_err(|error| StorageBackendError::backend("transform", error))
    }
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
) -> StorageBackendResult<Transforms> {
    let mut decoder = Decoder::new(memory);
    for (name, text) in catalog.metadata_with_prefix(PREFIX)? {
        decoder.entry(&name, &text)?;
    }
    Ok(decoder.registry)
}

pub struct TransformCatalogInput(ImageDecoder<Transforms, StorageBackendError>);

impl TransformCatalogInput {
    pub fn new(
        catalog: Arc<dyn CatalogFacade>,
        limits: CatalogInputLimits,
        mutations: &MemoryBudget,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        control.check()?;
        limits.validate()?;
        let retained = control.clone();
        let mutations = mutations.clone();
        Ok(Self(ImageDecoder::new(
            control.memory(),
            control.cancellation(),
            |mut reader| async move {
                let mut work = reader.input();
                let rows = crate::catalog::text_records::rows(
                    catalog.as_ref(),
                    PREFIX,
                    limits,
                    &retained,
                    &mut work,
                )
                .await?;
                let (rows, _memory) = rows.into_parts();
                let mut decoder = Decoder::new(retained.memory());
                for row in rows {
                    work.checkpoint().await?;
                    decoder.entry(&row.name, &row.value)?;
                }
                Ok(decoder.registry.into_mutation_budget(&mutations))
            },
        )?))
    }

    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<Transforms>> {
        self.0
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}
