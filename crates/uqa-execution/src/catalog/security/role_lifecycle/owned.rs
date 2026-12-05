//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! DROP OWNED resolves the complete role list before observing shared dependencies or changing any catalog tuples.

use super::context::RoleExecutionContext;
use crate::{
    catalog::{
        projection::{CatalogDependencies, CatalogObject, RelationKind},
        security::{
            database_lifecycle, roles::locking::RoleLockContext, table_grants::TableGrantContext,
        },
    },
    routines::privileges::RoutinePrivilegeContext,
    row_locks::{
        binding::{bind_relation, RelationBinding},
        RelationLockMode,
    },
    schema::{
        deletion::{catalog_dependencies, perform_deletion, CatalogRemovalContext},
        namespaces::privileges,
        types,
    },
};
use std::collections::{BTreeMap, BTreeSet};
use uqa_core::catalog_role::RoleIdentity;
use uqa_sql::{
    ast::DropOwnedStmt,
    catalog::{
        dependencies::{
            ObjectAddress, SharedDependencyKind, DATABASE_CLASS, PARAMETER_ACL_CLASS,
            PROCEDURE_CLASS, RELATION_CLASS, ROLE_CLASS, ROLE_MEMBERSHIP_CLASS,
        },
        roles::{identity::RoleBinding, resolve_role_specification, role_inherits},
        DATABASE_OID,
    },
    SQLError,
};

pub struct DropOwnedContext<'a> {
    pub roles: RoleExecutionContext<'a>,
    pub removal: CatalogRemovalContext<'a>,
    pub schemas: privileges::SchemaPrivilegeContext<'a>,
    pub database: database_lifecycle::DatabasePrivilegeContext<'a>,
    pub tables: TableGrantContext<'a>,
    pub types: types::TypeLifecycleContext<'a>,
    pub routines: RoutinePrivilegeContext<'a>,
}

struct Targets {
    names: BTreeSet<String>,
    identities: BTreeSet<RoleIdentity>,
    oids: BTreeSet<u32>,
}

impl Targets {
    fn bind(
        context: &RoleExecutionContext<'_>,
        statement: &DropOwnedStmt,
    ) -> Result<Self, SQLError> {
        let locks = RoleLockContext {
            roles: context.analysis.roles,
            session: context.locks,
        };
        let current = context.analysis.names.current_role();
        let definitions = context.analysis.roles.role_definitions();
        let selected = statement
            .roles
            .iter()
            .map(|spec| resolve_role_specification(context.analysis.names, spec).bind(&definitions))
            .collect::<Result<Vec<_>, _>>()?;
        drop(definitions);
        let ordered: BTreeMap<_, _> = selected.iter().map(|role| (role.oid, role)).collect();
        for role in ordered.values() {
            locks.lock(role, RelationLockMode::AccessExclusive)?;
        }
        let definitions = context.analysis.roles.role_definitions();
        let memberships = context.analysis.roles.role_memberships();
        let mut names = BTreeSet::new();
        for role in &selected {
            let name = role.require_name(&definitions)?;
            if !role_inherits(&definitions, &memberships, &current, role) {
                return Err(SQLError::Diagnostic {
                    sqlstate: "42501".into(),
                    message: "permission denied to drop objects".into(),
                    detail: Some(format!(
                        "Only roles with privileges of role \"{name}\" may drop objects owned by it."
                    )),
                    hint: None,
                });
            }
            names.insert(name.to_owned());
        }
        for role in &selected {
            if CatalogDependencies::role_is_pinned(role.oid) {
                return Err(SQLError::Routine { sqlstate: "2BP01".into(), message: format!("cannot drop objects owned by role {} because they are required by the database system", uqa_sql::expr::quote_ident(role.require_name(&definitions)?)) });
            }
        }
        Ok(Self {
            names,
            identities: selected.iter().map(RoleBinding::identity).collect(),
            oids: ordered.into_keys().collect(),
        })
    }

    fn objects(
        &self,
        catalog: &CatalogDependencies,
        kind: SharedDependencyKind,
    ) -> BTreeSet<ObjectAddress> {
        catalog
            .shared()
            .iter()
            .filter(|dependency| {
                dependency.kind == kind
                    && dependency.referenced.class_id == ROLE_CLASS
                    && self.oids.contains(&dependency.referenced.object_id)
                    && (i64::from(dependency.database) == DATABASE_OID
                        || (kind == SharedDependencyKind::ACL && dependency.database == 0))
            })
            .map(|dependency| dependency.dependent)
            .collect()
    }
}

impl DropOwnedContext<'_> {
    pub fn execute(&self, statement: &DropOwnedStmt) -> Result<(), SQLError> {
        let targets = Targets::bind(&self.roles, statement)?;
        self.roles.publication.prepare_writer()?;
        let catalog = catalog_dependencies(&self.removal.catalog)?;
        let acls: BTreeSet<_> = targets
            .objects(&catalog, SharedDependencyKind::ACL)
            .into_iter()
            .map(|address| ObjectAddress::whole(address.class_id, address.object_id))
            .collect();
        for address in acls {
            self.remove_acl(&catalog, &targets, address)?;
        }
        let mut empty_policies = Vec::new();
        for policy in targets.objects(&catalog, SharedDependencyKind::Policy) {
            if self.remove_policy_roles(policy, &targets.identities)? {
                empty_policies.push(policy);
            }
        }
        perform_deletion(
            &self.removal,
            |catalog| {
                Ok(targets
                    .objects(catalog, SharedDependencyKind::Owner)
                    .into_iter()
                    .chain(empty_policies.iter().copied())
                    .collect())
            },
            statement.cascade,
        )
    }

    fn remove_policy_roles(
        &self,
        address: ObjectAddress,
        roles: &BTreeSet<RoleIdentity>,
    ) -> Result<bool, SQLError> {
        let locked = bind_relation(
            self.removal.locks,
            RelationLockMode::AccessExclusive,
            false,
            || {
                let catalog = catalog_dependencies(&self.removal.catalog)?;
                let Some(CatalogObject::Policy { relation, .. }) = catalog.catalog_object(address)
                else {
                    return Ok(None);
                };
                let name = relation.qualified_name();
                Ok(Some(RelationBinding {
                    object_id: self.removal.identities.relation_object_id(&name)?,
                    name,
                    value: relation,
                }))
            },
            |_| Ok(()),
        )?;
        let Some(table) = locked else {
            return Ok(false);
        };
        self.removal.locks.prepare_definition_write()?;
        crate::schema::table_alteration::row_security::remove_roles(
            &self.removal.tables.sequences.dependencies.schema,
            &table.value,
            address.object_id,
            roles,
        )
    }

    fn remove_acl(
        &self,
        catalog: &CatalogDependencies,
        targets: &Targets,
        address: ObjectAddress,
    ) -> Result<(), SQLError> {
        match address.class_id {
            DATABASE_CLASS => {
                return database_lifecycle::remove_role_grants(&self.database, &targets.names)
            }
            PARAMETER_ACL_CLASS => {
                let name = catalog
                    .parameter_acl_name(address.object_id)
                    .ok_or_else(|| {
                        SQLError::Internal("missing parameter ACL in dependency snapshot".into())
                    })?;
                return self.tables.remove_parameter_role_grants(
                    name,
                    address.object_id,
                    &targets.identities,
                );
            }
            ROLE_MEMBERSHIP_CLASS => {
                return self.remove_membership(address.object_id, &targets.identities)
            }
            PROCEDURE_CLASS => {
                return crate::routines::privileges::remove_role_grants(
                    &self.routines,
                    address.object_id,
                    &targets.identities,
                )
            }
            _ => {}
        }
        match catalog.catalog_object(address) {
            Some(CatalogObject::Relation {
                identity,
                kind: RelationKind::Sequence,
                ..
            }) => self.tables.sequences.remove_role_grants(
                &identity,
                address.object_id,
                &targets.names,
            ),
            Some(CatalogObject::Relation { identity, kind, .. }) => {
                self.tables
                    .remove_role_grants(identity, kind, address.object_id, &targets.names)
            }
            Some(CatalogObject::Type(oid)) => {
                types::remove_role_grants(&self.types, oid, &targets.identities)
            }
            Some(CatalogObject::ForeignServer { name, object_id }) => {
                self.removal.foreign_servers.remove_role_grants(
                    uqa_sql::ast::ForeignUsageTarget::Server,
                    &name,
                    address,
                    object_id,
                    &targets.identities,
                )
            }
            Some(CatalogObject::ForeignWrapper { name, object_id }) => {
                self.removal.foreign_servers.remove_role_grants(
                    uqa_sql::ast::ForeignUsageTarget::DataWrapper,
                    &name,
                    address,
                    object_id,
                    &targets.identities,
                )
            }
            Some(CatalogObject::LargeObject(oid)) => self
                .removal
                .large_objects
                .remove_role_grants(oid, &targets.identities),
            Some(CatalogObject::DefaultACL(key)) => {
                crate::catalog::security::default_acl::remove_grantees(
                    self.removal.default_acls,
                    key,
                    &targets.identities,
                )
            }
            Some(CatalogObject::Schema(name)) => privileges::remove_role_grants(
                &self.schemas,
                &name,
                address.object_id,
                &targets.names,
            ),
            None if address.class_id == RELATION_CLASS => {
                if let Some(system) = uqa_sql::catalog::SystemRelation::all()
                    .find(|relation| relation.oid() == i64::from(address.object_id))
                {
                    return self.tables.remove_role_grants(
                        uqa_core::RelationIdentity::new(system.namespace(), system.name()),
                        system.relation_kind(),
                        address.object_id,
                        &targets.names,
                    );
                }
                Ok(())
            }
            other => Err(SQLError::Internal(format!(
                "unhandled role ACL dependency {address:?} ({other:?})"
            ))),
        }
    }

    fn remove_membership(&self, oid: u32, roles: &BTreeSet<RoleIdentity>) -> Result<(), SQLError> {
        let mut memberships = self.roles.registry.write_memberships();
        let Some((key, _)) = memberships.iter().find(|(_, edge)| {
            edge.oid == i64::from(oid) && roles.contains(&edge.grantor.identity())
        }) else {
            return Ok(());
        };
        let key = *key;
        let mut next = memberships.clone();
        // A membership depends on its own grantor. PostgreSQL deletes that pg_auth_members row directly, leaving rows issued by other grantors in place.
        next.remove(&key)?;
        self.roles
            .publication
            .persist_memberships(&memberships, &next)?;
        **memberships = next;
        drop(memberships);
        self.roles.publication.catalog_changed();
        Ok(())
    }
}
