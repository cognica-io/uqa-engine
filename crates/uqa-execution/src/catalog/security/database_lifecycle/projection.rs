//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL scans select a database tuple from the data snapshot. `PostgreSQL` clears a dormant login flag in place. Other database writes replace the tuple.

use super::{input::DatabaseCatalogInput, DatabaseAuthority, DATABASE_SECURITY_METADATA_KEY};
use crate::catalog::{event_triggers, CatalogReadView, PhysicalCatalogRows};
use uqa_sql::{catalog::security::database::stored::StoredSecurity, SQLError};
use uqa_storage::{catalog::input::CatalogInputLimits, StorageBackendError};

pub(in crate::catalog) fn database_row(
    view: &CatalogReadView,
) -> Result<(DatabaseAuthority, bool), SQLError> {
    let Some(PhysicalCatalogRows {
        catalog,
        control: Some(control),
    }) = view.physical_catalog.as_deref()
    else {
        // Without a retained storage transaction the selected row belongs to the captured catalog generation.
        return Ok((
            (*view.snapshot().definitions.database_security).clone(),
            view.has_login_event_triggers(),
        ));
    };
    let limit = control.memory().limit();
    let limits = CatalogInputLimits {
        maximum_key_bytes: limit,
        maximum_value_bytes: limit,
    };
    let mut input = DatabaseCatalogInput::historical_tuple(catalog.clone(), limits, control)
        .map_err(read_error)?;
    let row = loop {
        if let Some(row) = input.advance(usize::MAX).map_err(read_error)? {
            break row;
        }
    };
    let enabled = match row.login_event_flag() {
        Some(flag) => flag,
        None => event_triggers::persistence::restore(
            catalog.as_ref(),
            control.memory(),
            control.cancellation(),
        )
        .map_err(read_error)?
        .has_enabled_login(),
    };
    if !enabled {
        return Ok((row, false));
    }
    // Only login cleanup can change true to false, and it commits by itself.
    // A different first successor is an ordinary replacement: any later clear belongs to that successor.
    let successor = catalog
        .following_metadata_with_control(DATABASE_SECURITY_METADATA_KEY, limits, control)
        .map_err(read_error)?;
    if let Some(json) = successor {
        let production = control.production_control();
        let protocol = super::input::scalar_protocol(&production).map_err(read_error)?;
        let header = StoredSecurity::header_from_json(&json, protocol, &production)?;
        super::persistence::require_version(header.database_security_format).map_err(read_error)?;
        return Ok((row, header.has_login_event_triggers.unwrap_or(true)));
    }
    Ok((row, true))
}

fn read_error(error: StorageBackendError) -> SQLError {
    crate::storage_errors::storage_error("read database catalog tuple", &error)
}
