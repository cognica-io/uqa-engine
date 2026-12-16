//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Complete physical metadata families precede their owner's semantic interpretation.

mod fixed;
pub(crate) use fixed::fixed_records;

use std::sync::Arc;
use uqa_core::{
    image_io::{AsyncImageInput, ImageDecoder},
    memory::{Budgeted, BudgetedVec, ProductionControl},
};
use uqa_storage::{
    catalog::{
        input::CatalogInputLimits,
        text_input::{CatalogTextRow, CatalogTextStep},
    },
    read_control::StorageReadControl,
    CatalogFacade, StorageBackendError, StorageBackendResult,
};

pub(crate) async fn rows(
    catalog: &dyn CatalogFacade,
    prefix: &str,
    limits: CatalogInputLimits,
    control: &StorageReadControl,
    work: &mut AsyncImageInput<'_>,
) -> StorageBackendResult<BudgetedVec<Budgeted<CatalogTextRow>>> {
    work.checkpoint().await?;
    let mut source = catalog.begin_metadata_input(prefix, limits, control)?;
    let mut rows = BudgetedVec::new(control.memory());
    loop {
        work.checkpoint().await?;
        match source.advance()? {
            CatalogTextStep::Pending => (),
            CatalogTextStep::Row(row) => rows.push(row)?,
            CatalogTextStep::Complete => return Ok(rows),
        }
    }
}

/// Decode a catalog family after reading its physical records, yielding between rows under the original input allowance.
pub(crate) fn decode_rows<S, T>(
    catalog: Arc<dyn CatalogFacade>,
    prefix: &'static str,
    limits: CatalogInputLimits,
    control: &StorageReadControl,
    mut state: S,
    mut entry: impl FnMut(&mut S, &CatalogTextRow, &ProductionControl<'_>) -> StorageBackendResult<()>
        + Send
        + 'static,
    finish: impl FnOnce(S) -> T + Send + 'static,
) -> StorageBackendResult<ImageDecoder<T, StorageBackendError>>
where
    S: Send + 'static,
    T: Send + 'static,
{
    control.check()?;
    limits.validate()?;
    let retained = control.clone();
    Ok(ImageDecoder::new(
        control.memory(),
        control.cancellation(),
        |mut reader| async move {
            let mut work = reader.input();
            let production = ProductionControl::new(
                retained.memory(),
                retained.cancellation(),
                work.cancellation,
            );
            let records = rows(catalog.as_ref(), prefix, limits, &retained, &mut work).await?;
            let (records, _memory) = records.into_parts();
            for record in records {
                work.checkpoint().await?;
                entry(&mut state, &record, &production)?;
            }
            Ok(finish(state))
        },
    )?)
}

pub(crate) fn claim_oid(text: &str) -> Option<u32> {
    if text.is_empty()
        || text.len() > 10
        || (text.len() > 1 && text.starts_with('0'))
        || !text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    text.parse().ok()
}

/// Combine the latest committed rows with this transaction's writes and deletions. Temporary definitions retain their session-local root.
pub(crate) fn merge_private<K, T>(
    catalog: Option<&dyn CatalogFacade>,
    current: &uqa_sql::catalog::named_definitions::DefinitionRegistry<K, T>,
    committed: &uqa_sql::catalog::named_definitions::DefinitionRegistry<K, T>,
    kind: &'static str,
    metadata_key: impl Fn(&K) -> String,
) -> StorageBackendResult<uqa_sql::catalog::named_definitions::DefinitionRegistry<K, T>>
where
    K: uqa_sql::catalog::named_definitions::DefinitionKey + Clone,
    T: uqa_sql::catalog::named_definitions::StoredDefinition<K::View>,
{
    let mut merged = current.temporary_only();
    merged.replace_durable(committed.clone());
    if let Some(catalog) = catalog {
        for (key, row) in current.iter() {
            let name = key.borrow();
            if !row.is_temporary(name)
                && !current.shares_definition(name, committed)
                && catalog.metadata_has_private_changes(&metadata_key(key))?
            {
                merged
                    .insert(key.clone(), row.clone())
                    .map_err(|error| uqa_storage::StorageBackendError::backend(kind, error))?;
            }
        }
        for key in committed.keys() {
            let name = key.borrow();
            if !current.contains_key(name)
                && catalog.metadata_has_private_changes(&metadata_key(key))?
            {
                merged
                    .remove(name)
                    .map_err(|error| uqa_storage::StorageBackendError::backend(kind, error))?;
            }
        }
    }
    Ok(merged)
}

/// Address-keyed families share the overlay and both input paths. The owner
/// supplies its canonical metadata key and the checked decoder for one row.
macro_rules! address_records {
    ($registry:ident,$input:ident,$label:literal) => {
        use std::sync::Arc;
        use uqa_core::{
            image_io::{ImageDecodeWindow, ImageDecoder},
            memory::MemoryBudget,
            CancellationToken,
        };
        use uqa_storage::{catalog::input::CatalogInputLimits, read_control::StorageReadControl};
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
                |&address| metadata_key(address),
            )
        }

        pub fn restore(
            catalog: &dyn CatalogFacade,
            memory: &MemoryBudget,
            cancellation: &CancellationToken,
        ) -> StorageBackendResult<$registry> {
            let mut registry = $registry::with_budget(memory);
            let control = ProductionControl::new(memory, cancellation, cancellation);
            for (name, text) in catalog.metadata_with_prefix(PREFIX)? {
                decode(&mut registry, &name, &text, &control)?;
            }
            Ok(registry)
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
                    $registry::with_budget(control.memory()),
                    |registry, row, control| decode(registry, &row.name, &row.value, control),
                    move |registry| registry.into_mutation_budget(&mutations),
                )?))
            }

            pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<$registry>> {
                self.0
                    .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
            }
        }
    };
}
pub(crate) use address_records;
