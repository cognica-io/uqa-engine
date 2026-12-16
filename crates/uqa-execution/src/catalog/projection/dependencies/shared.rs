//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `pg_shdepend` rows as `recordDependencyOnOwner` and `updateAclDependencies` record them: each owner, and each role an object's privileges name as a grantee or grantor other than its owner, unless the role is pinned. Role memberships depend on their grantors.

use super::{DependencyBuilder, MemberObject};
use std::collections::BTreeSet;
use uqa_core::catalog_role::{BoundACLEntry, RoleIdentity};
use uqa_sql::catalog::dependencies::{
    ObjectAddress, SharedDependency, SharedDependencyKind, DATABASE_CLASS, EVENT_TRIGGER_CLASS,
    FOREIGN_SERVER_CLASS, NAMESPACE_CLASS, PROCEDURE_CLASS, PUBLICATION_CLASS, RELATION_CLASS,
    ROLE_CLASS, ROLE_MEMBERSHIP_CLASS, TYPE_CLASS,
};
use uqa_sql::SQLError;
use uqa_sql::{
    ast::ObjectACLEntry,
    catalog::security::rights::{ObjectRights, Privilege},
};

impl DependencyBuilder<'_> {
    pub(super) fn record_shared(&mut self) -> Result<(), SQLError> {
        let database = super::catalog_oid(uqa_sql::catalog::DATABASE_OID)?;
        self.record_shared_namespaces(database);
        self.record_shared_relations(database)?;
        self.record_policies(database);
        self.record_owners_without_acl(database);
        for row in self.catalog.snapshot().definitions.model_instances.values() {
            let object = ObjectAddress::whole(
                uqa_sql::catalog::dependencies::MODEL_INSTANCE_CLASS,
                row.oid.get(),
            );
            self.record_owned(
                (database, object),
                row.owner,
                row.grants
                    .iter()
                    .map(|grant| (Some(grant.grantee), grant.grantor)),
            );
        }
        for (&object, initial) in self
            .catalog
            .snapshot()
            .definitions
            .initial_privileges
            .iter()
        {
            self.record_grant_dependencies(
                (database, object),
                None,
                initial.acl.iter().map(|entry| (entry.role, entry.grantor)),
                SharedDependencyKind::InitialACL,
            );
        }
        self.record_shared_objects(database)?;
        self.record_shared_memberships()
    }

    /// The database, which every database shares, and its schemas.
    fn record_shared_namespaces(&mut self, database: u32) {
        let snapshot = self.catalog.snapshot();
        let definitions = &snapshot.definitions;
        for subscription in definitions.subscriptions.values() {
            let address = ObjectAddress::whole(
                uqa_sql::catalog::dependencies::SUBSCRIPTION_CLASS,
                subscription.oid.get(),
            );
            self.record_owned((0, address), subscription.owner, []);
        }
        for row in definitions.parameter_grants.values() {
            let address =
                ObjectAddress::whole(uqa_sql::catalog::dependencies::PARAMETER_ACL_CLASS, row.oid);
            self.record_privileges(
                (0, address),
                Some(RoleIdentity::BOOTSTRAP),
                row.acl.iter().map(|entry| (entry.role, entry.grantor)),
            );
        }
        for (name, row) in definitions.statistics_objects.iter() {
            let address = ObjectAddress::whole(
                uqa_sql::catalog::dependencies::STATISTIC_EXT_CLASS,
                row.oid.get(),
            );
            self.record_namespace(address, &name.schema);
            self.record_owned((database, address), row.owner, std::iter::empty());
        }
        for (&oid, change) in definitions.collation_definitions.iter() {
            if let uqa_sql::catalog::collations::registry::CollationChange::Defined(entry) = change
            {
                let address =
                    ObjectAddress::whole(uqa_sql::catalog::dependencies::COLLATION_CLASS, oid);
                self.record_namespace(address, &entry.identity.schema);
                self.record_owned((database, address), entry.owner, std::iter::empty());
            }
        }
        for (&oid, object) in definitions.large_objects.iter() {
            let address =
                ObjectAddress::whole(uqa_sql::catalog::dependencies::LARGE_OBJECT_CLASS, oid);
            self.record_owned(
                (database, address),
                object.owner,
                object
                    .acl
                    .iter()
                    .flatten()
                    .map(|entry| (entry.role, entry.grantor)),
            );
        }
        for config in definitions.text_search_definitions.configurations() {
            let address = ObjectAddress::whole(
                uqa_sql::catalog::dependencies::TEXT_SEARCH_CONFIG_CLASS,
                config.oid,
            );
            self.record_owned((database, address), config.owner, std::iter::empty());
        }
        for (&key, row) in definitions.default_acls.iter() {
            let address =
                ObjectAddress::whole(uqa_sql::catalog::dependencies::DEFAULT_ACL_CLASS, row.oid);
            self.record_owned(
                (database, address),
                key.owner,
                row.acl.iter().map(|entry| (entry.role, entry.grantor)),
            );
            if key.namespace != 0 {
                self.recorder.record(
                    address,
                    ObjectAddress::whole(NAMESPACE_CLASS, key.namespace),
                    uqa_sql::catalog::dependencies::DependencyKind::Auto,
                );
            }
        }
        let security = definitions.database_security.as_ref();
        self.record_owned(
            (0, ObjectAddress::whole(DATABASE_CLASS, database)),
            security.role_owner,
            security
                .acl
                .iter()
                .flatten()
                .map(|entry| (entry.role, entry.grantor)),
        );
        for (name, security) in definitions.schemas.iter() {
            let Some(oid) = self.objects.namespace_oid(name) else {
                continue;
            };
            self.record_bound_acl(
                database,
                ObjectAddress::whole(NAMESPACE_CLASS, oid),
                security.role_owner,
                security.acl.as_deref(),
            );
        }
    }

    /// Tables, views, materialized views and foreign tables with their columns' privileges, and privileges granted on the system catalogs, which the bootstrap superuser owns.
    fn record_shared_relations(&mut self, database: u32) -> Result<(), SQLError> {
        let snapshot = self.catalog.snapshot();
        let definitions = &snapshot.definitions;
        let relations = snapshot
            .tables
            .iter()
            .map(|(identity, table)| (identity, table.security.as_ref().clone()))
            .chain(
                definitions
                    .views
                    .iter()
                    .map(|(identity, view)| (identity, view.security.clone())),
            )
            .chain(
                definitions
                    .foreign_table_security
                    .iter()
                    .map(|(identity, security)| (identity, security.clone())),
            )
            .collect::<Vec<_>>();
        for (identity, security) in relations {
            let Some(oid) = self.objects.relation_oid(identity) else {
                continue;
            };
            let columns = self
                .objects
                .relation(oid)
                .map(|relation| {
                    uqa_sql::catalog::relation_attributes::column_names(&relation.columns)
                })
                .transpose()?
                .unwrap_or_default();
            self.record_relation_privileges(database, oid, &security, &columns);
        }
        for (identity, entry) in definitions.system_relation_security.iter() {
            let Some(relation) =
                uqa_sql::catalog::SystemRelation::at(&identity.schema, &identity.name)
            else {
                continue;
            };
            let Ok(oid) = u32::try_from(relation.oid()) else {
                continue;
            };
            let security = entry.security(relation);
            self.record_relation_privileges(
                database,
                oid,
                &security,
                &uqa_sql::catalog::relation_attributes::consecutive_names(relation.column_names())?,
            );
        }
        Ok(())
    }

    /// The privileges of a relation and of each of its columns, named in `columns` in column-number order.
    fn record_relation_privileges(
        &mut self,
        database: u32,
        oid: u32,
        security: &uqa_sql::catalog::security::BoundTableSecurity,
        columns: &[(i16, String)],
    ) {
        self.record_bound_acl(
            database,
            ObjectAddress::whole(RELATION_CLASS, oid),
            security.role_owner,
            security.acl.as_deref(),
        );
        for (column, acl) in &security.column_acls {
            let Some(number) = columns
                .iter()
                .find(|(_, name)| name == column)
                .map(|(number, _)| i32::from(*number))
            else {
                continue;
            };
            self.record_bound_acl(
                database,
                ObjectAddress::column(oid, number),
                security.role_owner,
                Some(acl),
            );
        }
    }

    /// Sequences, enums, domains, composite types and routines. A composite type's relation records no owner of its own: `heap_create_with_catalog` leaves ownership to the row type.
    fn record_owners_without_acl(&mut self, database: u32) {
        let definitions = &self.catalog.snapshot().definitions;
        let publications = definitions
            .publications
            .values()
            .map(|p| (PUBLICATION_CLASS, p.oid, p.owner));
        let triggers = definitions
            .event_triggers
            .values()
            .map(|t| (EVENT_TRIGGER_CLASS, t.oid, t.owner));
        let extensions = definitions.installed_extensions.values().map(|e| {
            (
                uqa_sql::catalog::dependencies::EXTENSION_CLASS,
                e.oid,
                e.owner,
            )
        });
        let operators = definitions.operators.values().map(|row| {
            (
                uqa_sql::catalog::dependencies::OPERATOR_CLASS,
                row.oid,
                row.owner,
            )
        });
        let support = definitions.index_support.values().filter_map(|row| {
            let (kind, named) = row.object.declaration()?;
            Some((kind.catalog_class(), row.oid, named.owner))
        });
        for (class, oid, owner) in publications
            .chain(triggers)
            .chain(extensions)
            .chain(operators)
            .chain(support)
        {
            self.record_owned(
                (database, ObjectAddress::whole(class, oid.get())),
                owner,
                [],
            );
        }
    }

    fn record_shared_objects(&mut self, database: u32) -> Result<(), SQLError> {
        let catalog = self.catalog;
        let snapshot = catalog.snapshot();
        for (identity, security) in snapshot.definitions.sequences.security().iter() {
            let Some(oid) = self.objects.relation_oid(identity) else {
                continue;
            };
            self.record_bound_acl(
                database,
                ObjectAddress::whole(RELATION_CLASS, oid),
                security.role_owner,
                security.acl.as_deref(),
            );
        }
        self.record_shared_types(database);
        for (oid, security) in snapshot.definitions.builtin_routine_security.iter() {
            self.record_owned(
                (database, ObjectAddress::whole(PROCEDURE_CLASS, *oid)),
                RoleIdentity::BOOTSTRAP,
                security
                    .execute_acl
                    .iter()
                    .map(|entry| (entry.role, entry.grantor)),
            );
        }
        for server in snapshot.definitions.foreign_servers.values() {
            self.record_single_acl(
                database,
                ObjectAddress::whole(FOREIGN_SERVER_CLASS, server.metadata.oid),
                server.metadata.owner,
                Privilege::Usage,
                server.metadata.usage_acl.as_deref(),
            );
        }
        for wrapper in snapshot.definitions.foreign_wrappers.values() {
            self.record_single_acl(
                database,
                ObjectAddress::whole(
                    uqa_sql::catalog::dependencies::FOREIGN_WRAPPER_CLASS,
                    wrapper.identity.oid,
                ),
                wrapper.owner,
                Privilege::Usage,
                wrapper.usage_acl.as_deref(),
            );
        }
        for (key, mapping) in snapshot.definitions.user_mappings.iter() {
            if let Some(role) = key.role {
                self.record_role(
                    database,
                    ObjectAddress::whole(
                        uqa_sql::catalog::dependencies::USER_MAPPING_CLASS,
                        mapping.oid,
                    ),
                    role.oid,
                    SharedDependencyKind::Owner,
                );
            }
        }
        for function in catalog.all_sql_functions() {
            let oid = super::catalog_oid(super::super::user_routine_catalog_oid(&function)?)?;
            let owner = uqa_sql::routines::security::bound_routine_owner(&function.def)?;
            self.record_single_acl(
                database,
                ObjectAddress::whole(PROCEDURE_CLASS, oid),
                owner,
                Privilege::Execute,
                function.def.execute_acl.as_deref(),
            );
        }
        Ok(())
    }

    /// Types own their generated arrays; shells have no array identity.
    fn record_shared_types(&mut self, database: u32) {
        let catalog = self.catalog;
        for definition in catalog.shells() {
            self.record_single_acl(
                database,
                ObjectAddress::whole(TYPE_CLASS, definition.oid),
                definition.owner,
                Privilege::Usage,
                definition.usage_acl.as_deref(),
            );
        }
        for definition in catalog.enums() {
            self.record_single_acl(
                database,
                ObjectAddress::whole(TYPE_CLASS, definition.oid),
                definition.owner,
                Privilege::Usage,
                definition.usage_acl.as_deref(),
            );
        }
        for definition in catalog.ranges() {
            self.record_single_acl(
                database,
                ObjectAddress::whole(TYPE_CLASS, definition.oid),
                definition.owner,
                Privilege::Usage,
                definition.usage_acl.as_deref(),
            );
        }
        for definition in catalog.domains() {
            self.record_single_acl(
                database,
                ObjectAddress::whole(TYPE_CLASS, definition.oid),
                definition.owner,
                Privilege::Usage,
                definition.usage_acl.as_deref(),
            );
        }
        for definition in catalog.composites() {
            self.record_single_acl(
                database,
                ObjectAddress::whole(TYPE_CLASS, definition.oid),
                definition.owner,
                Privilege::Usage,
                definition.usage_acl.as_deref(),
            );
        }
    }

    fn record_single_acl(
        &mut self,
        database: u32,
        object: ObjectAddress,
        owner: RoleIdentity,
        right: Privilege,
        acl: Option<&[ObjectACLEntry]>,
    ) {
        self.record_owned(
            (database, object),
            owner,
            acl.into_iter()
                .flatten()
                .map(|grant| (grant.role, grant.grantor)),
        );
        if let Some(output) = &mut self.captured_acls {
            output.owners.insert(object, owner);
            let Some(acl) = acl else { return };
            let privileges = ObjectRights::of(&[right]);
            output.entries.insert(
                object,
                acl.iter()
                    .map(|entry| BoundACLEntry {
                        role: entry.role,
                        grantor: entry.grantor,
                        privileges,
                        grant_options: if entry.grant_option {
                            privileges
                        } else {
                            ObjectRights::default()
                        },
                    })
                    .collect(),
            );
        }
    }

    fn record_bound_acl<P: Copy + Into<ObjectRights>>(
        &mut self,
        database: u32,
        object: ObjectAddress,
        owner: RoleIdentity,
        acl: Option<&[BoundACLEntry<P>]>,
    ) {
        if object.sub_id == 0 {
            self.record_role(database, object, owner.oid, SharedDependencyKind::Owner);
            if let Some(output) = &mut self.captured_acls {
                output.owners.insert(object, owner);
            }
        }
        let Some(acl) = acl else { return };
        self.record_privileges(
            (database, object),
            Some(owner),
            acl.iter().map(|entry| (entry.role, entry.grantor)),
        );
        if let Some(output) = &mut self.captured_acls {
            output.entries.insert(
                object,
                acl.iter()
                    .map(|entry| BoundACLEntry {
                        role: entry.role,
                        grantor: entry.grantor,
                        privileges: entry.privileges.into(),
                        grant_options: entry.grant_options.into(),
                    })
                    .collect(),
            );
        }
    }

    /// A role membership, which every database shares, has no owner; its grantor is recorded as privileges are.
    fn record_shared_memberships(&mut self) -> Result<(), SQLError> {
        let snapshot = self.catalog.snapshot();
        for membership in snapshot.definitions.role_memberships.values() {
            let oid = super::catalog_oid(membership.oid)?;
            let (member, role) = (
                super::catalog_oid(membership.member.identity().oid)?,
                super::catalog_oid(membership.role.identity().oid)?,
            );
            self.objects.add_member(
                ROLE_MEMBERSHIP_CLASS,
                oid,
                MemberObject::Membership { member, role },
            );
            self.record_privileges(
                (0, ObjectAddress::whole(ROLE_MEMBERSHIP_CLASS, oid)),
                None,
                [(None, membership.grantor.identity())],
            );
        }
        Ok(())
    }

    /// `recordDependencyOnOwner`, then `recordDependencyOnNewAcl`.
    fn record_owned(
        &mut self,
        (database, object): (u32, ObjectAddress),
        owner: RoleIdentity,
        acl: impl IntoIterator<Item = (Option<RoleIdentity>, RoleIdentity)>,
    ) {
        self.record_role(database, object, owner.oid, SharedDependencyKind::Owner);
        self.record_privileges((database, object), Some(owner), acl);
    }

    /// `updateAclDependencies`: each distinct role an ACL names as a grantee or grantor, except PUBLIC and the owner, whose ownership is recorded instead.
    fn record_privileges(
        &mut self,
        (database, object): (u32, ObjectAddress),
        owner: Option<RoleIdentity>,
        acl: impl IntoIterator<Item = (Option<RoleIdentity>, RoleIdentity)>,
    ) {
        self.record_grant_dependencies((database, object), owner, acl, SharedDependencyKind::ACL);
    }

    fn record_grant_dependencies(
        &mut self,
        (database, object): (u32, ObjectAddress),
        owner: Option<RoleIdentity>,
        acl: impl IntoIterator<Item = (Option<RoleIdentity>, RoleIdentity)>,
        kind: SharedDependencyKind,
    ) {
        let mut roles = BTreeSet::new();
        for (grantee, grantor) in acl {
            roles.extend(grantee.map(|grantee| grantee.oid));
            roles.insert(grantor.oid);
        }
        if let Some(owner) = owner {
            roles.remove(&owner.oid);
        }
        for role in roles {
            self.record_role(database, object, role, kind);
        }
    }

    /// A dependency on a pinned role is not recorded.
    pub(super) fn record_role(
        &mut self,
        database: u32,
        dependent: ObjectAddress,
        role: i64,
        kind: SharedDependencyKind,
    ) {
        let Ok(role) = u32::try_from(role) else {
            return;
        };
        let referenced = ObjectAddress::whole(ROLE_CLASS, role);
        if self.objects.is_unpinned(referenced) {
            self.shared.push(SharedDependency {
                database,
                dependent,
                referenced,
                kind,
            });
        }
    }
}
