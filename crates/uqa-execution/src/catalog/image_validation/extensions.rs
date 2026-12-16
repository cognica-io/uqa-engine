//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Verify ownership, namespaces, ordered prerequisite identities and unique
//! membership against the same catalog generation before publishing a restore.
use crate::catalog::{namespaces::schema_oid, selection_work::inline, CatalogReadView};
use uqa_core::{
    memory::{BudgetedMap, MemoryBudget},
    CancellationToken,
};
use uqa_sql::{
    catalog::{
        dependencies::{ObjectAddress, EXTENSION_CLASS, NAMESPACE_CLASS},
        security::authority::AuthorityCatalog,
        CatalogWork,
    },
    SQLError,
};

pub fn validate(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<(), SQLError> {
    inline(with_work(catalog, memory, cancellation, &mut ()))
}

fn invalid(kind: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX001".into(),
        message: format!("invalid restored extension {kind}"),
    }
}

pub(super) async fn with_work(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let definitions = &catalog.snapshot().definitions;
    let installed = &definitions.installed_extensions;
    if installed.is_empty()
        && definitions.model_instances.is_empty()
        && definitions.model_statistics.is_empty()
        && definitions.initial_privileges.is_empty()
        && definitions.operators.is_empty()
        && definitions.index_support.is_empty()
    {
        return Ok(());
    }
    let owners =
        AuthorityCatalog::new_with_work(&definitions.roles, memory, cancellation, work).await?;
    let mut identities = BudgetedMap::new(memory);
    let mut members = BudgetedMap::new(memory);
    let mut namespaces = BudgetedMap::new(memory);
    let mut configurations = BudgetedMap::new(memory);
    collect_operator_namespaces(catalog, &owners, &mut namespaces, work).await?;
    for (builtin, _) in definitions.packages.bootstrap() {
        identities.insert(builtin.oid, ())?;
        for member in builtin.members {
            members.insert(*member, ())?;
        }
    }
    for (name, row) in installed.durable_entries() {
        owners.checkpoint(work).await?;
        owners.role(row.owner)?;
        if identities.insert(row.oid.get(), ())?.is_some() {
            return Err(invalid("object identity"));
        }
        namespaces.insert(row.namespace, false)?;
        let registered = definitions
            .packages
            .resolve_installation(name, row)
            .map_err(|_| invalid("package contract"))?;
        let release = registered
            .available_versions()
            .find(|release| release.version == row.version)
            .ok_or_else(|| invalid("installed version"))?;
        if row.prerequisites.len() != release.control.requires.len() {
            return Err(invalid("prerequisite count"));
        }
        for (dependency, oid) in release.control.requires.iter().zip(&row.prerequisites) {
            owners.checkpoint(work).await?;
            let expected = installed
                .get(dependency)
                .map(|other| other.oid.get())
                .or_else(|| {
                    definitions
                        .packages
                        .get(dependency)
                        .and_then(|p| p.bootstrap())
                        .map(|b| b.oid)
                });
            if expected != Some(oid.get()) {
                return Err(invalid("prerequisite identity"));
            }
        }
        for &member in &row.members {
            owners.checkpoint(work).await?;
            if member.class_id == EXTENSION_CLASS
                || member == ObjectAddress::whole(NAMESPACE_CLASS, row.namespace.get())
                || members.insert(member, ())?.is_some()
            {
                return Err(invalid("membership"));
            }
        }
        for config in &row.configuration {
            owners.checkpoint(work).await?;
            if configurations
                .insert((row.oid, config.relation), ())?
                .is_some()
            {
                return Err(invalid("configuration"));
            }
        }
    }

    validate_model_instances(
        catalog,
        &owners,
        &mut namespaces,
        memory,
        cancellation,
        work,
    )
    .await?;
    validate_initial_privileges(catalog, &owners, work).await?;
    validate_namespaces(catalog, &owners, &mut namespaces, work).await?;
    owners.retire(work).await?;
    Ok(())
}

async fn validate_initial_privileges(
    catalog: &CatalogReadView,
    owners: &AuthorityCatalog<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let definitions = &catalog.snapshot().definitions;
    for (_, privileges) in definitions.initial_privileges.durable_entries() {
        owners.checkpoint(work).await?;
        for grant in &privileges.acl {
            owners.checkpoint(work).await?;
            if let Some(grantee) = grant.role {
                owners.role(grantee)?;
            }
            owners.role(grant.grantor)?;
        }
    }
    Ok(())
}

async fn validate_model_instances(
    catalog: &CatalogReadView,
    owners: &AuthorityCatalog<'_>,
    namespaces: &mut BudgetedMap<std::num::NonZeroU32, bool>,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let definitions = &catalog.snapshot().definitions;
    let installed = &definitions.installed_extensions;
    let mut objects = BudgetedMap::new(memory);
    let mut model_oids = BudgetedMap::new(memory);
    let mut summaries = 0;
    for (key, row) in definitions.model_instances.durable_entries() {
        owners.checkpoint(work).await?;
        let (namespace, _) = uqa_sql::catalog::extensions::StoredModelInstance::split_key(key)
            .ok_or_else(|| invalid("model namespace"))?;
        namespaces.insert(namespace, false)?;
        owners.role(row.owner)?;
        if objects.insert(row.object_id, ())?.is_some() || model_oids.insert(row.oid, ())?.is_some()
        {
            return Err(invalid("model instance identity"));
        }
        let runtime = definitions
            .packages
            .installed_model(installed, row)
            .map_err(|_| invalid("model installation"))?;
        let format = runtime
            .descriptor
            .format(row.format_id())
            .ok_or_else(|| invalid("model format"))?;

        if let Some(stats) = definitions.model_statistics.get(&row.oid.to_string()) {
            if stats.oid != row.oid
                || stats.object_id != row.object_id
                || stats.index_generation != row.index_generation
                || stats.sections.len() != format.sections.len()
            {
                return Err(invalid("model statistics identity"));
            }
            for (measured, section) in stats.sections.iter().zip(&format.sections) {
                owners.checkpoint(work).await?;
                if measured.section != section.id.0
                    || measured.key_bytes
                        > measured
                            .records
                            .saturating_mul(i64::from(section.key_bytes.get()))
                    || measured.value_bytes
                        > measured
                            .records
                            .saturating_mul(i64::from(section.value_bytes.get()))
                {
                    return Err(invalid("model section statistics"));
                }
            }
            summaries += 1;
        }
        runtime.validate_configuration(
            row.format_id(),
            row.configuration()?,
            memory,
            cancellation,
        )?;
        for grant in &row.grants {
            owners.checkpoint(work).await?;
            owners.role(grant.grantor)?;
            owners.role(grant.grantee)?;
            if format.operation(grant.operation_id()).is_none() {
                return Err(invalid("model operation grant"));
            }
        }
    }
    if summaries != definitions.model_statistics.len() {
        return Err(invalid("orphan model statistics"));
    }
    Ok(())
}

async fn collect_operator_namespaces(
    catalog: &CatalogReadView,
    owners: &AuthorityCatalog<'_>,
    namespaces: &mut BudgetedMap<std::num::NonZeroU32, bool>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let definitions = &catalog.snapshot().definitions;
    // A refresh retains session definitions. The image owns only the
    // durable roots and cannot resolve a session's temporary namespace.
    for (_, row) in definitions.index_support.durable_entries() {
        owners.checkpoint(work).await?;
        if let Some((_, named)) = row.object.declaration() {
            owners.role(named.owner)?;
            namespaces.insert(named.namespace, false)?;
        }
    }
    for (_, row) in definitions.operators.durable_entries() {
        owners.checkpoint(work).await?;
        owners.role(row.owner)?;
        namespaces.insert(row.namespace, false)?;
    }
    Ok(())
}

async fn validate_namespaces(
    catalog: &CatalogReadView,
    owners: &AuthorityCatalog<'_>,
    namespaces: &mut BudgetedMap<std::num::NonZeroU32, bool>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    for schema in catalog.snapshot().definitions.schemas.keys() {
        owners.checkpoint(work).await?;
        if let Some(present) = namespaces.get_mut(&schema_oid(catalog, schema)?) {
            if *present {
                return Err(invalid("ambiguous schema"));
            }
            *present = true;
        }
    }
    for (_, present) in namespaces.iter() {
        owners.checkpoint(work).await?;
        if !present {
            return Err(invalid("schema"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::image_validation::tests::{snapshot, windows_until_rejected};
    use uqa_core::{
        catalog_role::{BoundACLEntry, RoleIdentity},
        memory::RetainedValue,
    };
    use uqa_sql::catalog::{
        extensions::ExtensionPrivileges,
        security::rights::{ObjectRights, Privilege},
        PG_CATALOG_SCHEMA,
    };

    #[test]
    fn grants_surviving_uninstall_still_require_the_original_role_incarnation() {
        let mut snapshot = snapshot();
        assert!(snapshot.definitions.installed_extensions.is_empty());
        let mut replaced = RoleIdentity::BOOTSTRAP;
        replaced.object_id[0] ^= 1;
        let namespace =
            u32::try_from(uqa_sql::catalog::oids::schema_oid(PG_CATALOG_SCHEMA)).unwrap();
        RetainedValue::make_mut(&mut snapshot.definitions.initial_privileges)
            .insert(
                ObjectAddress::whole(NAMESPACE_CLASS, namespace),
                ExtensionPrivileges {
                    acl: vec![BoundACLEntry {
                        role: Some(replaced),
                        grantor: RoleIdentity::BOOTSTRAP,
                        privileges: ObjectRights::of(&[Privilege::Usage]),
                        grant_options: ObjectRights::default(),
                    }],
                },
            )
            .unwrap();
        let view = CatalogReadView::new(snapshot);
        let diagnostic = "missing or replaced role incarnation";
        let error = validate(
            &view,
            &MemoryBudget::new(16 << 20),
            &CancellationToken::new(),
        )
        .unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{error}");
        windows_until_rejected(&view, 1, diagnostic);
    }
}
