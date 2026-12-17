//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Store model instances as distinct, versioned named tuples in the catalog.
crate::catalog::named_tuples::stored_rows!(
    extensions,
    ModelInstances,
    StoredModelInstance,
    ModelInstanceInput,
    ModelInstance,
    "uqa.model-instance.v1:"
);

use super::runtime::{models::ModelRuntime, ExtensionRegistry};
use uqa_sql::catalog::extensions::{InstalledExtensions, PackageError};

impl ExtensionRegistry {
    /// The package may export models from several extensions. The selected
    /// export must belong to the exact installation referenced by this row.
    pub fn installed_model(
        &self,
        installed: &InstalledExtensions,
        row: &StoredModelInstance,
    ) -> Result<ModelRuntime<'_>, PackageError> {
        let (name, installation) = installed.by_oid(row.extension.get()).ok_or_else(|| {
            PackageError::Missing("model installation", row.extension.to_string())
        })?;
        let extension = self.resolve_installation(name, installation)?;
        let runtime = self.model_runtime(&installation.package, row.model_id())?;
        if !extension
            .definition()
            .models
            .iter()
            .any(|model| model.id == runtime.descriptor.id)
        {
            return Err(PackageError::Invalid("model installation", name.into()));
        }
        Ok(runtime)
    }
}

use super::{error, ExtensionPublication};
use crate::row_locks::shared_objects::SharedObjectLockSession;
use std::collections::BTreeSet;
use uqa_sql::catalog::roles::RoleIdentity;

mod analysis;
mod commands;
mod mutations;
mod scans;
mod stream;
pub use commands::ModelCommand;
pub(crate) use commands::ModelStatement;
pub use stream::ModelScanContext;
mod records;
pub(crate) mod reports;

fn change(
    registry: &dyn ExtensionPublication,
    previous: Option<&str>,
    next: Option<(&str, StoredModelInstance)>,
) -> Result<(), SQLError> {
    let rows = named_tuples::changed(
        registry.model_instances(),
        registry.named_tuple_storage(),
        previous,
        next,
    )?;
    registry.publish_model_instances(rows);
    Ok(())
}

fn vanished(oid: u32) -> SQLError {
    error(
        "42704",
        format!("data model instance with OID {oid} does not exist"),
    )
}

pub(crate) fn remove(registry: &dyn ExtensionPublication, oid: u32) -> Result<(), SQLError> {
    let rows = registry.model_instances();
    let (name, row) = rows.by_oid(oid).ok_or_else(|| vanished(oid))?;
    let mut records = records::Records::current(registry);
    records.retire(row, registry)?;
    analysis::publish(registry, row, None)?;
    change(registry, Some(name), None)?;
    records.publish(registry);
    Ok(())
}

pub(crate) fn reassign(
    registry: &dyn ExtensionPublication,
    oid: u32,
    recipient: RoleIdentity,
) -> Result<(), SQLError> {
    let rows = registry.model_instances();
    let (name, row) = rows.by_oid(oid).ok_or_else(|| vanished(oid))?;
    let mut next = row.clone();
    next.owner = recipient;
    for grant in &mut next.grants {
        if grant.grantor == row.owner {
            grant.grantor = recipient;
        }
    }
    next.grants.retain(|grant| grant.grantee != recipient);
    next.grants.sort_unstable();
    next.grants.dedup();
    change(registry, Some(name), Some((name, next)))
}

pub(crate) fn remove_grants(
    registry: &dyn ExtensionPublication,
    locks: &dyn SharedObjectLockSession,
    oid: u32,
    roles: &BTreeSet<RoleIdentity>,
) -> Result<(), SQLError> {
    let rows = registry.model_instances();
    let Some((name, _)) = rows.by_oid(oid) else {
        return Ok(());
    };
    named_tuples::with_locked(
        locks,
        name,
        || registry.model_instances(),
        |_| vanished(oid),
        |row| {
            if row.oid.get() != oid {
                return Err(vanished(oid));
            }
            let mut next = row.clone();
            next.grants
                .retain(|grant| !roles.contains(&grant.grantee) && !roles.contains(&grant.grantor));
            change(registry, Some(name), Some((name, next)))
        },
    )?;
    Ok(())
}
