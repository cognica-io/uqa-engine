//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Complete physical metadata families precede their owner's semantic interpretation.

use uqa_core::{
    image_io::AsyncImageInput,
    memory::{Budgeted, BudgetedVec},
};
use uqa_storage::{
    catalog::{
        input::CatalogInputLimits,
        text_input::{CatalogTextRow, CatalogTextStep},
    },
    read_control::StorageReadControl,
    CatalogFacade, StorageBackendResult,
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
    K: uqa_sql::catalog::named_definitions::DefinitionKey<View = K> + Clone,
    T: uqa_sql::catalog::named_definitions::StoredDefinition<K>,
{
    let mut merged = current.temporary_only();
    merged.replace_durable(committed.clone());
    if let Some(catalog) = catalog {
        for (key, row) in current.iter() {
            if !row.is_temporary(key)
                && !current.shares_definition(key, committed)
                && catalog.metadata_has_private_changes(&metadata_key(key))?
            {
                merged
                    .insert(key.clone(), row.clone())
                    .map_err(|error| uqa_storage::StorageBackendError::backend(kind, error))?;
            }
        }
        for key in committed.keys() {
            if !current.contains_key(key)
                && catalog.metadata_has_private_changes(&metadata_key(key))?
            {
                merged
                    .remove(key)
                    .map_err(|error| uqa_storage::StorageBackendError::backend(kind, error))?;
            }
        }
    }
    Ok(merged)
}
