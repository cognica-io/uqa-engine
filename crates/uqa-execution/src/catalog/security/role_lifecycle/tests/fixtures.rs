//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::context::{
    RoleDefinitionWrite, RoleMembershipWrite, RolePublication, RoleRegistry,
};
use super::*;
use crate::row_locks::shared_objects::SharedCatalogLock;
use std::{
    cell::{Cell, Ref, RefCell, RefMut},
    ops::{Deref, DerefMut},
};
use uqa_core::RelationIdentity;
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::catalog::roles::{RoleDefinitions, RoleMemberships};
use uqa_sql::catalog::security::schema_registry::SchemaRegistry;
use uqa_sql::{
    ast::RoleAttribute,
    catalog::{
        roles::{
            definition::{RoleNotices, RoleValidationContext},
            dependencies::context::{
                RoleDependencyCatalog, RoleDependencyRead, RoleTableSecurity, RoleTablesRead,
            },
            guards::{RoleCatalogGuards, RoleDefinitionRead, RoleMembershipRead},
            RoleDefinition, RoleMembership, RoleReferenceNames,
        },
        security::database::BoundDatabaseSecurity,
    },
};

pub(super) struct Catalog {
    labels: RefCell<uqa_sql::catalog::security_labels::SecurityLabels>,
    comments: RefCell<crate::catalog::comments::CommentRegistry>,
    pub settings: RefCell<uqa_sql::catalog::roles::settings::RoleSettings>,
    pub roles: RefCell<RoleDefinitions>,
    pub memberships: RefCell<RoleMemberships>,
    pub current: RefCell<String>,
    pub events: RefCell<Vec<String>>,
    pub fail_membership_persistence: Cell<bool>,
    pub epoch: Cell<usize>,
    pub locks: crate::row_locks::RowLockManager,
    pub cancel: uqa_core::CancellationToken,
    pub refreshed_roles: RefCell<std::collections::VecDeque<RoleDefinitions>>,
    pub refreshed_memberships: RefCell<std::collections::VecDeque<RoleMemberships>>,
    pub writer_memberships: RefCell<Option<RoleMemberships>>,
    pub catalog_locks: RefCell<Vec<(u32, Option<u32>, crate::row_locks::RelationLockMode)>>,
    pub tuple_locks: RefCell<Vec<(u32, u32, crate::row_locks::RelationLockMode)>>,
    database: BoundDatabaseSecurity,
    schemas: SchemaRegistry,
    views: uqa_sql::catalog::stored_view::ViewDefinitions,
    foreign_tables: uqa_sql::catalog::security::foreign_tables::ForeignTableSecurities,
    system_relations: uqa_sql::catalog::security::system_relations::SystemRelationSecurities,
    sequences: uqa_sql::catalog::security::sequence_registry::SequenceSecurities,
    routines: uqa_sql::routines::registry::RoutineRegistry,
    domains:
        uqa_sql::catalog::type_definitions::TypeDefinitions<uqa_sql::catalog::domain::StoredDomain>,
}
impl Catalog {
    pub fn new() -> Self {
        Self {
            settings: RefCell::default(),
            labels: RefCell::default(),
            comments: RefCell::default(),
            roles: RefCell::new(
                RoleDefinitions::try_from_iter([("uqa".into(), RoleDefinition::bootstrap())])
                    .unwrap(),
            ),
            memberships: RefCell::new(RoleMemberships::new()),
            current: RefCell::new("uqa".into()),
            events: RefCell::new(Vec::new()),
            fail_membership_persistence: Cell::new(false),
            epoch: Cell::new(0),
            locks: crate::row_locks::RowLockManager::new(),
            cancel: uqa_core::CancellationToken::new(),
            refreshed_roles: RefCell::new(std::collections::VecDeque::new()),
            refreshed_memberships: RefCell::new(std::collections::VecDeque::new()),
            writer_memberships: RefCell::new(None),
            catalog_locks: RefCell::new(Vec::new()),
            tuple_locks: RefCell::new(Vec::new()),
            database: BoundDatabaseSecurity::bootstrap(),
            schemas: SchemaRegistry::new(),
            views: uqa_sql::catalog::stored_view::ViewDefinitions::new(),
            foreign_tables:
                uqa_sql::catalog::security::foreign_tables::ForeignTableSecurities::default(),
            system_relations:
                uqa_sql::catalog::security::system_relations::SystemRelationSecurities::new(),
            sequences: uqa_sql::catalog::security::sequence_registry::SequenceSecurities::default(),
            routines: uqa_sql::routines::registry::RoutineRegistry::new(),
            domains: crate::catalog::domain::DomainRegistry::new(),
        }
    }
    pub fn context(&self) -> RoleExecutionContext<'_> {
        RoleExecutionContext {
            password_settings: uqa_sql::catalog::roles::password::PasswordSettings::default(),
            cancellation: &self.cancel,
            analysis: RoleValidationContext {
                names: self,
                roles: self,
                notices: self,
            },
            registry: self,
            publication: self,
            dependencies: self,
            locks: self,
            temporary_roles: self,
        }
    }
    pub fn role(&self, name: &str, attributes: &[RoleAttribute]) {
        let mut statement = create(name);
        statement.attributes = attributes.iter().copied().collect();
        let index = self.roles.borrow().len();
        let definition =
            RoleDefinition::from_create(&statement, 20_000 + index as i64, [index as u8; 16]);
        self.roles
            .borrow_mut()
            .insert(name.into(), definition)
            .unwrap();
    }
    pub fn membership(&self, role: &str, member: &str, grantor: &str) {
        use uqa_sql::catalog::roles::identity::RoleBinding;
        let roles = self.roles.borrow();
        let membership = RoleMembership {
            oid: 30_000 + self.memberships.borrow().len() as i64,
            role: RoleBinding::from_definition(&roles[role]).unwrap(),
            member: RoleBinding::from_definition(&roles[member]).unwrap(),
            grantor: RoleBinding::from_definition(&roles[grantor]).unwrap(),
            admin_option: true,
            inherit_option: false,
            set_option: false,
        };
        self.memberships
            .borrow_mut()
            .insert(membership.key(), membership)
            .unwrap();
    }
    pub fn released(&self) {
        assert!(self.roles.try_borrow_mut().is_ok());
        assert!(self.memberships.try_borrow_mut().is_ok());
    }
    fn event(&self, value: &str) {
        self.events.borrow_mut().push(value.into());
    }
}
/// The fixture's shared dependencies are its memberships' grantors, which `pg_shdepend` records as privileges.
impl super::super::context::RoleSharedDependencies for Catalog {
    fn role_dependency_detail(
        &self,
        role: uqa_sql::catalog::roles::RoleIdentity,
    ) -> Result<Option<String>, SQLError> {
        use uqa_sql::catalog::dependencies::{
            shared_dependency_detail, ObjectAddress, SharedDependency, SharedDependencyKind,
            ROLE_CLASS, ROLE_MEMBERSHIP_CLASS,
        };
        self.released();
        self.event("shared dependencies");
        let memberships = self.memberships.borrow();
        let address = |oid: i64| u32::try_from(oid).expect("fixture OIDs fit in u32");
        let rows = memberships
            .values()
            .map(|membership| SharedDependency {
                database: 0,
                dependent: ObjectAddress::whole(ROLE_MEMBERSHIP_CLASS, address(membership.oid)),
                referenced: ObjectAddress::whole(ROLE_CLASS, membership.grantor.oid),
                kind: SharedDependencyKind::Acl,
            })
            .collect::<Vec<_>>();
        shared_dependency_detail(
            &rows,
            ObjectAddress::whole(ROLE_CLASS, address(role.oid)),
            &|object| {
                Ok(memberships
                    .values()
                    .find(|membership| address(membership.oid) == object.object_id)
                    .map(|membership| {
                        format!(
                            "membership of role {} in role {}",
                            membership.member.name, membership.role.name
                        )
                    }))
            },
        )
    }
}
impl crate::catalog::security::roles::temporary::TemporaryRoleDependencyReads for Catalog {
    fn peer_temporary_role_reference(&self, _: u32) -> Result<bool, SQLError> {
        self.released();
        Ok(false)
    }
}
pub(super) fn create(name: &str) -> CreateRoleStmt {
    CreateRoleStmt {
        name: name.into(),
        attributes: uqa_core::memory::OwnedSet::from([RoleAttribute::Inherit]),
        connection_limit: -1,
        credentials: uqa_sql::ast::RoleCredentialOptions::default(),
        in_roles: Vec::new(),
        role_members: Vec::new(),
        admin_members: Vec::new(),
    }
}
struct Read<'a, T> {
    value: Ref<'a, T>,
    catalog: &'a Catalog,
    name: &'static str,
}
impl<T> Deref for Read<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}
impl<T> Drop for Read<'_, T> {
    fn drop(&mut self) {
        self.catalog.event(&format!("release {}", self.name));
    }
}
struct Write<'a, T> {
    value: RefMut<'a, T>,
    catalog: &'a Catalog,
    name: &'static str,
}
impl<T> Deref for Write<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}
impl<T> DerefMut for Write<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.catalog.event(&format!("publish {}", self.name));
        &mut self.value
    }
}
impl<T> Drop for Write<'_, T> {
    fn drop(&mut self) {
        self.catalog.event(&format!("release {}", self.name));
    }
}
impl RoleReferenceNames for Catalog {
    fn outer_role(&self) -> uqa_sql::catalog::roles::RoleReference {
        self.current_role()
    }
    fn current_role(&self) -> RoleReference {
        self.event("current");
        self.current.borrow().clone().into()
    }
    fn session_role(&self) -> RoleReference {
        self.event("session");
        "uqa".into()
    }
}
impl RoleCatalogGuards for Catalog {
    fn role_definitions(&self) -> RoleDefinitionRead<'_> {
        self.event("read roles");
        Box::new(Read {
            value: self.roles.borrow(),
            catalog: self,
            name: "roles",
        })
    }
    fn role_memberships(&self) -> RoleMembershipRead<'_> {
        self.event("read memberships");
        Box::new(Read {
            value: self.memberships.borrow(),
            catalog: self,
            name: "memberships",
        })
    }
}
impl RoleRegistry for Catalog {
    fn write_roles(&self) -> RoleDefinitionWrite<'_> {
        self.event("write roles");
        Box::new(Write {
            value: self.roles.borrow_mut(),
            catalog: self,
            name: "roles",
        })
    }
    fn write_memberships(&self) -> RoleMembershipWrite<'_> {
        self.event("write memberships");
        Box::new(Write {
            value: self.memberships.borrow_mut(),
            catalog: self,
            name: "memberships",
        })
    }
}
impl RolePublication for Catalog {
    fn prepare_writer(&self) -> Result<(), SQLError> {
        self.released();
        self.event("writer");
        if let Some(memberships) = self.writer_memberships.borrow_mut().take() {
            *self.memberships.borrow_mut() = memberships;
        }
        Ok(())
    }
    fn persist_roles(&self, _: &RoleDefinitions, _: &RoleDefinitions) -> Result<(), SQLError> {
        assert!(self.roles.try_borrow_mut().is_err());
        self.event("persist roles");
        Ok(())
    }
    fn persist_memberships(
        &self,
        _: &RoleMemberships,
        _: &RoleMemberships,
    ) -> Result<(), SQLError> {
        assert!(self.roles.try_borrow_mut().is_err());
        assert!(self.memberships.try_borrow_mut().is_err());
        self.event("persist memberships");
        if self.fail_membership_persistence.get() {
            return Err(SQLError::Internal("membership write failed".into()));
        }
        Ok(())
    }
    fn catalog_changed(&self) {
        self.released();
        self.event("epoch");
        self.epoch.set(self.epoch.get() + 1);
    }
    fn set_current_role(&self, target: Option<uqa_sql::catalog::roles::identity::RoleBinding>) {
        self.released();
        self.event("set current");
        *self.current.borrow_mut() = target.map_or_else(|| "uqa".into(), |role| role.name);
    }
    fn set_session_authorization(&self, target: uqa_sql::catalog::roles::identity::RoleBinding) {
        self.released();
        self.event("set authorization");
        *self.current.borrow_mut() = target.name;
    }
}
impl RoleNotices for Catalog {
    fn notice(&self, notice: uqa_sql::SQLNotice) {
        self.released();
        self.event(&format!("{}: {}", notice.level.as_str(), notice.message));
    }
}
struct EmptyTables;
impl RoleTablesRead for EmptyTables {
    fn iter(&self) -> Box<dyn Iterator<Item = (&RelationIdentity, &dyn RoleTableSecurity)> + '_> {
        Box::new(std::iter::empty())
    }
}
impl RoleDependencyCatalog for Catalog {
    fn database(&self) -> RoleDependencyRead<'_, BoundDatabaseSecurity> {
        self.event("database");
        Box::new(&self.database)
    }
    fn schemas(&self) -> RoleDependencyRead<'_, SchemaRegistry> {
        self.event("schemas");
        Box::new(&self.schemas)
    }
    fn tables(&self) -> Box<dyn RoleTablesRead + '_> {
        self.event("tables");
        Box::new(EmptyTables)
    }
    fn views(&self) -> RoleDependencyRead<'_, uqa_sql::catalog::stored_view::ViewDefinitions> {
        self.event("views");
        Box::new(&self.views)
    }
    fn foreign_tables(
        &self,
    ) -> RoleDependencyRead<'_, uqa_sql::catalog::security::foreign_tables::ForeignTableSecurities>
    {
        self.event("foreign");
        Box::new(&self.foreign_tables)
    }
    fn sequences(
        &self,
    ) -> RoleDependencyRead<'_, uqa_sql::catalog::security::sequence_registry::SequenceSecurities>
    {
        self.event("sequences");
        Box::new(&self.sequences)
    }
    fn routines(&self) -> RoleDependencyRead<'_, uqa_sql::routines::registry::RoutineRegistry> {
        self.event("routines");
        Box::new(&self.routines)
    }
    fn domains(
        &self,
    ) -> RoleDependencyRead<
        '_,
        uqa_sql::catalog::type_definitions::TypeDefinitions<uqa_sql::catalog::domain::StoredDomain>,
    > {
        self.event("domains");
        Box::new(&self.domains)
    }
}

impl uqa_sql::catalog::security::system_relations::SystemRelationSecurityCatalog for Catalog {
    fn system_relation_securities(
        &self,
    ) -> uqa_sql::catalog::security::system_relations::SystemRelationSecurityRead<'_> {
        Box::new(&self.system_relations)
    }
}

impl crate::row_locks::shared_objects::SharedObjectLockSession for Catalog {
    fn acquire_shared_catalog(
        &self,
        target: crate::row_locks::shared_objects::SharedCatalogLock<'_>,
        mode: crate::row_locks::RelationLockMode,
    ) -> Result<crate::row_locks::ScopedRelationLock<'_>, SQLError> {
        self.released();
        match target {
            SharedCatalogLock::Tuple { class_id, oid } => {
                self.event("lock role tuple");
                self.tuple_locks.borrow_mut().push((class_id, oid, mode));
            }
            SharedCatalogLock::Object { class_id, oid } => {
                self.event("lock role");
                self.catalog_locks
                    .borrow_mut()
                    .push((class_id, Some(oid), mode));
            }
            SharedCatalogLock::Name { class_id, .. } => {
                self.event("lock role");
                self.catalog_locks.borrow_mut().push((class_id, None, mode));
            }
            SharedCatalogLock::MemberName { .. } => panic!("roles have global catalog names"),
        }
        self.locks.acquire_scoped_relation(
            1,
            self.locks.shared_catalog_key(target),
            mode,
            (0, 1),
            &self.cancel,
        )
    }
    fn refresh_shared_catalog(&self) -> Result<(), SQLError> {
        self.released();
        self.event("refresh");
        if let Some(roles) = self.refreshed_roles.borrow_mut().pop_front() {
            *self.roles.borrow_mut() = roles;
        }
        if let Some(memberships) = self.refreshed_memberships.borrow_mut().pop_front() {
            *self.memberships.borrow_mut() = memberships;
        }
        Ok(())
    }
    fn next_catalog_oid(&self) -> Result<u32, SQLError> {
        self.locks.catalog_oids().next_oid(None, || Ok(None))
    }
}

impl crate::catalog::security::role_settings::RoleSettingsPublication for Catalog {
    fn role_settings(&self) -> uqa_sql::catalog::roles::settings::RoleSettings {
        self.settings.borrow().clone()
    }
    fn settings_catalog(&self) -> Option<&dyn uqa_storage::CatalogFacade> {
        None
    }
    fn publish_role_settings(&self, value: uqa_sql::catalog::roles::settings::RoleSettings) {
        *self.settings.borrow_mut() = value;
    }
}

impl crate::catalog::security_labels::SecurityLabelPublication for Catalog {
    fn security_labels(&self) -> uqa_sql::catalog::security_labels::SecurityLabels {
        self.labels.borrow().clone()
    }
    fn security_label_catalog(&self) -> Option<&dyn uqa_storage::CatalogFacade> {
        None
    }
    fn security_labels_write(
        &self,
    ) -> Box<dyn std::ops::DerefMut<Target = uqa_sql::catalog::security_labels::SecurityLabels> + '_>
    {
        Box::new(self.labels.borrow_mut())
    }
    fn security_labels_changed(&self) {}
}

impl crate::catalog::comments::CommentPublication for Catalog {
    fn comments(
        &self,
    ) -> Box<dyn std::ops::Deref<Target = crate::catalog::comments::CommentRegistry> + '_> {
        Box::new(self.comments.borrow())
    }
    fn comments_write(
        &self,
    ) -> Box<dyn std::ops::DerefMut<Target = crate::catalog::comments::CommentRegistry> + '_> {
        Box::new(self.comments.borrow_mut())
    }
    fn comment_catalog(&self) -> Option<&dyn uqa_storage::CatalogFacade> {
        None
    }
    fn comments_changed(&self) {}
}
