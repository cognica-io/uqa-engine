//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed-width OID tuples share the same bounded synchronous and resumable decoder.

macro_rules! fixed_records {
    ($label:literal, $input:ident, $registry:ident, $key:ident, $record:ident, $width:expr, $encode:ident, $decode:ident) => {
        use std::sync::Arc;
        use uqa_core::{
            image_io::{ImageDecodeWindow, ImageDecoder},
            memory::{BudgetedMap, MemoryBudget},
        };
        use uqa_sql::SQLError;
        use uqa_storage::{
            catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
            StorageBackendError, StorageBackendResult,
        };

        pub(super) fn write(
            catalog: &dyn CatalogFacade,
            key: $key,
            durable: Option<$record>,
        ) -> Result<(), SQLError> {
            let name = metadata_key(key);
            let change = match durable {
                Some(value) => {
                    let fields = value.$encode(key);
                    let text = serde_json::to_string(&fields).map_err(|error| {
                        SQLError::Internal(format!(concat!("serialize ", $label, ": {}"), error))
                    })?;
                    catalog.set_metadata(&name, &text)
                }
                None => catalog.delete_metadata(&name),
            };
            change.map_err(|error| {
                uqa_sql::catalog::errors::storage_error(concat!("persist ", $label), &error)
            })
        }

        pub fn merge_private(
            catalog: Option<&dyn CatalogFacade>,
            current: &$registry,
            committed: &$registry,
        ) -> StorageBackendResult<$registry> {
            $crate::catalog::text_records::merge_private(
                catalog,
                current,
                committed,
                $label,
                |&key| metadata_key(key),
            )
        }

        struct Decoder {
            registry: $registry,
            oids: BudgetedMap<u32, ()>,
        }

        impl Decoder {
            fn new(memory: &MemoryBudget) -> Self {
                Self {
                    registry: $registry::with_budget(memory),
                    oids: BudgetedMap::new(memory),
                }
            }

            fn entry(&mut self, name: &str, text: &str) -> StorageBackendResult<()> {
                let decimal_digits =
                    usize::try_from(u32::MAX.ilog10()).expect("decimal digits") + 1;
                // Include the commas and brackets in the maximum JSON tuple length.
                if text.len() > $width * (decimal_digits + 1) + 1 {
                    return Err(StorageBackendError::Other(
                        concat!("invalid ", $label, " metadata length").into(),
                    ));
                }
                let fields = serde_json::from_str::<[u32; $width]>(text)?;
                let (key, row) = $record::$decode(fields).ok_or_else(|| {
                    StorageBackendError::Other(concat!("invalid ", $label, " identifiers").into())
                })?;
                if name != metadata_key(key) || self.oids.insert(row.oid.get(), ())?.is_some() {
                    return Err(StorageBackendError::Other(
                        concat!("invalid ", $label, " key or duplicate OID").into(),
                    ));
                }
                self.registry
                    .insert(key, row)
                    .map_err(|error| StorageBackendError::backend($label, error))
            }
        }

        pub fn restore(
            catalog: &dyn CatalogFacade,
            memory: &MemoryBudget,
        ) -> StorageBackendResult<$registry> {
            let mut decoder = Decoder::new(memory);
            for (name, text) in catalog.metadata_with_prefix(PREFIX)? {
                decoder.entry(&name, &text)?;
            }
            Ok(decoder.registry)
        }

        pub struct $input(ImageDecoder<$registry, StorageBackendError>);

        impl $input {
            pub fn new(
                catalog: Arc<dyn CatalogFacade>,
                limits: CatalogInputLimits,
                mutations: &MemoryBudget,
                control: &StorageReadControl,
            ) -> StorageBackendResult<Self> {
                let mutations = mutations.clone();
                Ok(Self($crate::catalog::text_records::decode_rows(
                    catalog,
                    PREFIX,
                    limits,
                    control,
                    Decoder::new(control.memory()),
                    |decoder, row, _| decoder.entry(&row.name, &row.value),
                    move |decoder| decoder.registry.into_mutation_budget(&mutations),
                )?))
            }

            pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<$registry>> {
                self.0
                    .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
            }
        }
    };
}
pub(crate) use fixed_records;
