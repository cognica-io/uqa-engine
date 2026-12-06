//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve catalog objects, retain their locks and check ownership for object annotations.

use super::{context::CatalogContext, CatalogReadView};
use crate::row_locks::{
    binding::{bind_relation, RelationBinding, RelationDefinitionSession},
    shared_objects::{SharedCatalogLock, SharedObjectLockSession},
    RelationLockMode,
};
use uqa_sql::{
    ast::{CatalogObjectTarget, RelationPersistence, RoleAttribute},
    catalog::{
        dependencies::{ObjectAddress, ROLE_CLASS},
        roles::{
            identity::RoleSubject, memberships::role_has_transitive_admin, role_inherits,
            RoleDefinition, RoleReference,
        },
        security::ownership::require_relation_ownership,
    },
    routines::{declaration::RoutineTypeCatalog, lifecycle::names::RoutineNameCatalog},
    SQLError,
};

mod targets;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AnnotationCommand {
    Comment,
    SecurityLabel,
}

impl AnnotationCommand {
    fn sql(self) -> &'static str {
        match self {
            Self::Comment => "COMMENT",
            Self::SecurityLabel => "SECURITY LABEL",
        }
    }
}

pub struct ObjectAnnotationContext<'a> {
    pub catalog: &'a CatalogContext<'a>,
    pub relations: &'a dyn RelationDefinitionSession,
    pub shared: &'a dyn SharedObjectLockSession,
    pub names: &'a dyn RoutineNameCatalog,
    pub types: &'a dyn RoutineTypeCatalog,
    pub command: AnnotationCommand,
}

pub(crate) struct AnnotatedObject {
    pub(crate) address: ObjectAddress,
    pub(crate) name: String,
    kind: &'static str,
    owner: i64,
    pub(crate) persistence: RelationPersistence,
    incarnation: Option<[u8; 16]>,
    pub(crate) unsupported_column_kind: Option<uqa_sql::catalog::resolution::CatalogRelationKind>,
}

impl AnnotatedObject {
    fn new(
        class: u32,
        oid: i64,
        kind: &'static str,
        name: &str,
        owner: i64,
    ) -> Result<Self, SQLError> {
        let oid = u32::try_from(oid).map_err(|err| SQLError::Internal(err.to_string()))?;
        Ok(Self {
            address: ObjectAddress::whole(class, oid),
            name: name.into(),
            kind,
            owner,
            persistence: RelationPersistence::Permanent,
            incarnation: None,
            unsupported_column_kind: None,
        })
    }
}

impl AnnotatedObject {
    pub(crate) fn require_owner<'a>(
        &self,
        catalog: &'a CatalogReadView,
        current: &RoleReference,
    ) -> Result<&'a RoleDefinition, SQLError> {
        let definitions = &catalog.snapshot().definitions;
        let role = current
            .role_definition(&definitions.roles)
            .ok_or_else(|| error("42501", "permission denied"))?;
        let superuser = role.has(RoleAttribute::Superuser);
        if !superuser {
            if self.address.class_id == ROLE_CLASS {
                let target = definitions.roles.get(&self.name).ok_or_else(|| {
                    error("42704", format!("role \"{}\" does not exist", self.name))
                })?;
                let detail = if target.has(RoleAttribute::Superuser) {
                    Some("The current user must have the SUPERUSER attribute.".to_owned())
                } else if !role.has(RoleAttribute::CreateRole) {
                    Some("The current user must have the CREATEROLE attribute.".to_owned())
                } else if !role_has_transitive_admin(
                    &definitions.role_memberships,
                    role.identity(),
                    target.identity(),
                ) {
                    Some(format!(
                        "The current user must have the ADMIN option on role \"{}\".",
                        target.name
                    ))
                } else {
                    None
                };
                if let Some(detail) = detail {
                    return Err(SQLError::Diagnostic {
                        sqlstate: "42501".into(),
                        message: "permission denied".into(),
                        detail: Some(detail),
                        hint: None,
                    });
                }
            } else {
                let owned = definitions
                    .roles
                    .values()
                    .find(|owner| owner.oid == self.owner)
                    .is_some_and(|owner| {
                        role_inherits(
                            &definitions.roles,
                            &definitions.role_memberships,
                            current,
                            &owner.identity(),
                        )
                    });
                require_relation_ownership(&self.name, self.kind, owned)?;
            }
        }
        Ok(role)
    }
}

impl ObjectAnnotationContext<'_> {
    pub(crate) fn lock_target(
        &self,
        target: &CatalogObjectTarget,
    ) -> Result<AnnotatedObject, SQLError> {
        if let Some((name, target)) = targets::relation_spec(target) {
            let binding = bind_relation(
                self.relations,
                RelationLockMode::ShareUpdateExclusive,
                false,
                || {
                    let (object, canonical) = targets::relation(self.catalog, name, target)?;
                    Ok(Some(RelationBinding {
                        name: canonical,
                        object_id: object.incarnation,
                        value: object,
                    }))
                },
                |_| Ok(()),
            )?;
            return binding
                .map(|binding| binding.value)
                .ok_or_else(|| error("42P01", format!("relation \"{name}\" does not exist")));
        }
        loop {
            let first = targets::object(self, target)?;
            let guard = self.shared.acquire_shared_catalog(
                SharedCatalogLock::Object {
                    class_id: first.address.class_id,
                    oid: first.address.object_id,
                },
                RelationLockMode::ShareUpdateExclusive,
            )?;
            self.shared.refresh_shared_catalog()?;
            let current = targets::object(self, target)?;
            if current.address == first.address && current.incarnation == first.incarnation {
                guard.retain();
                return Ok(current);
            }
        }
    }
}

fn error(state: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: state.into(),
        message: message.into(),
    }
}
