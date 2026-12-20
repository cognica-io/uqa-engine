//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Effective search-path selection over the caller's retained catalog and role.

use super::{CatalogReadView, RelationNameResolution};
mod input;
pub(crate) mod ownership;
mod production;
pub use input::current_schema_names_from_input;
pub use production::{
    current_schema_names_with_control, namespace_schema_exists,
    require_schema_privilege_with_control, schema_has_privilege_with_control,
};
pub(super) use production::{namespace_schema_exists_with_work, NamespaceWork};
use uqa_sql::catalog::{
    roles::identity::RoleSubject,
    security::{
        schema::{role_has_schema_privilege, SchemaACLPrivilege},
        BoundSchemaSecurity,
    },
};

pub(super) fn schema_security(
    catalog: &CatalogReadView,
    temporary_schema: &str,
    name: &str,
) -> Option<BoundSchemaSecurity> {
    if let Some(security) = catalog.schema_security(name) {
        return Some(security.clone());
    }
    match name {
        name if name == temporary_schema => Some(BoundSchemaSecurity::with_public_privileges(true)),
        name if catalog.contains_graph(name) => Some(BoundSchemaSecurity::bootstrap(name)),
        _ => BoundSchemaSecurity::builtin(name),
    }
}

fn usable_namespace(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    role: &(impl RoleSubject + ?Sized),
    name: &str,
) -> bool {
    if name == resolution.temporary_schema && !resolution.temporary_namespace_allocated {
        return false;
    }
    let Some(security) = schema_security(catalog, &resolution.temporary_schema, name) else {
        return false;
    };
    let definitions = &catalog.snapshot().definitions;
    security.resolve(&definitions.roles).is_ok_and(|security| {
        role_has_schema_privilege(
            &security,
            role,
            SchemaACLPrivilege::Usage,
            &definitions.roles,
            definitions,
        )
    })
}

struct ExplicitPath {
    names: Vec<String>,
    pending_temporary: bool,
}

/// The search path's schemas that exist and that the role may use, once each, with `pg_temp` standing for the session's temporary namespace once it exists, as `recomputeNamespacePath` lists them.
fn explicit_schema_names(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    role: &(impl RoleSubject + ?Sized),
) -> ExplicitPath {
    let mut names: Vec<String> = Vec::new();
    let mut pending_temporary = false;
    for name in resolution.search_path() {
        let name = if name == uqa_sql::catalog::temporary_namespace::TEMPORARY_SCHEMA_ALIAS {
            if !resolution.temporary_namespace_allocated {
                pending_temporary |= names.is_empty();
                continue;
            }
            &resolution.temporary_schema
        } else {
            name
        };
        if !names.contains(name) && usable_namespace(catalog, resolution, role, name) {
            names.push(name.clone());
        }
    }
    ExplicitPath {
        names,
        pending_temporary,
    }
}

/// `current_schema()`: the first schema of the explicit search path.
pub fn current_schema_name(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    role: &(impl RoleSubject + ?Sized),
) -> Option<String> {
    explicit_schema_names(catalog, resolution, role)
        .names
        .into_iter()
        .next()
}

/// `current_schemas(include_implicit)`: the explicit search path, which the implicitly searched schemas precede when asked for: the session's temporary namespace once it exists and then `pg_catalog`, each unless the path names it.
pub fn current_schema_names(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    role: &(impl RoleSubject + ?Sized),
    include_implicit: bool,
) -> Vec<String> {
    let explicit = explicit_schema_names(catalog, resolution, role);
    complete_path(explicit.names, resolution, include_implicit)
}

impl super::context::CatalogContext<'_> {
    /// Like `fetch_search_path`, materialize a pending creation namespace only for an actual inquiry. Visibility and binding can inspect the same path without allocating objects.
    pub fn fetch_search_path(&self, implicit: bool) -> Result<Vec<String>, SQLError> {
        let catalog = self.catalog.refreshed_catalog_snapshot()?;
        let resolution = self.session.relation_name_resolution();
        let path = explicit_schema_names(&catalog, &resolution, &self.current_role());
        if path.pending_temporary {
            self.namespaces.initialize_temporary_namespace()?;
            return self.current_schema_names(implicit);
        }
        Ok(complete_path(path.names, &resolution, implicit))
    }
}

fn complete_path(
    explicit: Vec<String>,
    resolution: &RelationNameResolution,
    include_implicit: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    if include_implicit {
        if resolution.temporary_namespace_allocated
            && !explicit.contains(&resolution.temporary_schema)
        {
            out.push(resolution.temporary_schema.clone());
        }
        let catalog_schema = uqa_sql::catalog::VirtualRelation::PgNamespace.namespace();
        if !explicit.iter().any(|name| name == catalog_schema) {
            out.push(catalog_schema.to_owned());
        }
    }
    out.extend(explicit);
    out
}

#[cfg(test)]
mod tests;

use crate::row_locks::{
    shared_objects::{SharedCatalogLock, SharedObjectLockSession},
    RelationLockMode,
};
use std::num::NonZeroU32;
use uqa_sql::{catalog::dependencies::NAMESPACE_CLASS, SQLError};
pub(super) fn schema_name(view: &CatalogReadView, oid: NonZeroU32) -> Result<String, SQLError> {
    for name in view.all_schema_names() {
        if schema_oid(view, &name)? == oid {
            return Ok(name);
        }
    }
    Err(SQLError::Internal(format!("missing namespace {oid}")))
}

pub(super) fn schema_oid(view: &CatalogReadView, schema: &str) -> Result<NonZeroU32, SQLError> {
    u32::try_from(super::projection::schema_object_oid(view, schema))
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| SQLError::Internal("invalid schema OID".into()))
}

/// Retain the identity checked after waiting for concurrent namespace changes.
pub(super) fn lock_schema(
    catalog: &super::context::CatalogContext<'_>,
    session: &dyn SharedObjectLockSession,
    name: &str,
) -> Result<NonZeroU32, SQLError> {
    let missing = || SQLError::Routine {
        sqlstate: "3F000".into(),
        message: format!("schema \"{name}\" does not exist"),
    };
    let view = catalog.catalog_read_view();
    if !view.has_schema(name) {
        return Err(missing());
    }
    let oid = schema_oid(&view, name)?;
    let lock = session.acquire_shared_catalog(
        SharedCatalogLock::Object {
            class_id: NAMESPACE_CLASS,
            oid: oid.get(),
        },
        RelationLockMode::AccessShare,
    )?;
    session.refresh_shared_catalog()?;
    let view = catalog.catalog_read_view();
    if !view.has_schema(name) || schema_oid(&view, name)? != oid {
        return Err(missing());
    }
    lock.retain();
    Ok(oid)
}
