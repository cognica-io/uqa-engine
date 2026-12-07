//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Observe the stored JSON marker without allocating discarded values or numeric lexemes.

use serde::de::Error as _;
use uqa_core::{
    json::{observe_json_text_with_control, JsonInputError},
    memory::ProductionControl,
    CancellationToken,
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
    StorageBackendError, StorageBackendResult,
};

pub(crate) fn check_format_with_control(
    catalog: &dyn CatalogFacade,
    limits: CatalogInputLimits,
    control: &StorageReadControl,
    invoking: &CancellationToken,
) -> StorageBackendResult<Option<u32>> {
    let production = ProductionControl::new(control.memory(), control.cancellation(), invoking);
    production.check()?;
    let Some(marker) = catalog.get_metadata_with_control(super::FORMAT_KEY, limits, control)?
    else {
        return Ok(None);
    };
    observe(&marker, production)?
        .map(Some)
        .ok_or_else(|| super::invalid("unsupported foreign-table server-reference format marker"))
}

fn observe(text: &str, control: ProductionControl<'_>) -> StorageBackendResult<Option<u32>> {
    let value =
        observe_json_text_with_control(text.as_bytes(), &control, Some(super::VERSION_FIELD))
            .map_err(|error| match error {
                JsonInputError::Diagnostic(_) | JsonInputError::Invalid => {
                    StorageBackendError::Serde(serde_json::Error::custom(
                        "invalid foreign-table server-reference format JSON",
                    ))
                }
                other => other.into(),
            })?;
    let field = value.field();
    Ok(field
        .unsigned
        .and_then(|value| u32::try_from(value).ok())
        .filter(|version| {
            field.present && !field.foreign && super::SUPPORTED_VERSIONS.contains(version)
        }))
}

#[cfg(test)]
mod tests;
