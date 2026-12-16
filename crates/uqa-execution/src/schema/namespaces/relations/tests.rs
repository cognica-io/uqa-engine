//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    sync::Arc,
};
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::catalog::roles::{RoleDefinitions, RoleMemberships};
use uqa_sql::catalog::security::schema_registry::SchemaRegistry;
use uqa_sql::catalog::{
    resolution::{candidates::SearchPathRead, creation::CreationRelationNames},
    roles::{
        guards::{RoleDefinitionRead, RoleMembershipRead},
        RoleDefinition,
    },
    security::{
        database::BoundDatabaseSecurity,
        database_inquiry::DatabaseSecurityRead,
        schema_inquiry::{GraphNamespaceRead, SchemaRegistryRead},
        BoundSchemaSecurity,
    },
    temporary_namespace::TemporaryNamespaceOids,
};
use uqa_storage::StorageBackendError;

struct Fixture {
    user: String,
    path: Vec<String>,
    schemas: RefCell<SchemaRegistry>,
    roles: RoleDefinitions,
    memberships: RoleMemberships,
    database: BoundDatabaseSecurity,
    events: RefCell<Vec<&'static str>>,
    allocated: Cell<bool>,
    deferred: bool,
    publish_on_fence: bool,
    fail: Option<&'static str>,
    locks: Arc<crate::row_locks::RowLockManager>,
    cancellation: uqa_core::CancellationToken,
    refreshes: RefCell<VecDeque<SchemaRegistry>>,
}
impl Fixture {
    fn new() -> Self {
        Self {
            user: "uqa".into(),
            path: vec!["tenant".into()],
            schemas: RefCell::new(SchemaRegistry::new()),
            roles: RoleDefinitions::initial_catalog(),
            memberships: RoleMemberships::new(),
            database: BoundDatabaseSecurity::bootstrap(),
            events: RefCell::new(Vec::new()),
            allocated: Cell::new(false),
            deferred: true,
            publish_on_fence: false,
            fail: None,
            locks: Arc::new(crate::row_locks::RowLockManager::new()),
            cancellation: uqa_core::CancellationToken::new(),
            refreshes: RefCell::new(VecDeque::new()),
        }
    }
    fn context(&self) -> RelationCreationContext<'_> {
        RelationCreationContext {
            defaults: self,
            tuples: self,
            names: self,
            roles: self,
            locks: self,
            schemas: self,
            database: self,
            state: self,
            relations: self,
            runtime: self,
        }
    }
    fn refresh(&self, kind: &'static str) -> StorageBackendResult<()> {
        self.events.borrow_mut().push(kind);
        if self.fail == Some(kind) {
            Err(StorageBackendError::Other(format!("{kind} failed")))
        } else {
            Ok(())
        }
    }
}
impl crate::catalog::identity::tuple_heap::RelationTupleAllocator for Fixture {
    fn allocate_relation_tuple(
        &self,
        kind: crate::catalog::identity::tuple_heap::RelationTupleKind,
    ) -> StorageBackendResult<uqa_core::TupleLocation> {
        self.locks.relation_heaps().allocate(kind, None, None)
    }
}
impl SharedObjectLockSession for Fixture {
    fn acquire_shared_catalog(
        &self,
        target: crate::row_locks::shared_objects::SharedCatalogLock<'_>,
        mode: crate::row_locks::RelationLockMode,
    ) -> Result<crate::row_locks::ScopedRelationLock<'_>, SQLError> {
        self.events.borrow_mut().push("namespace_lock");
        if self.fail == Some("namespace_lock") {
            return Err(SQLError::Routine {
                sqlstate: "55P03".into(),
                message: "namespace lock unavailable".into(),
            });
        }
        assert!(matches!(
            target,
            crate::row_locks::shared_objects::SharedCatalogLock::Object {
                class_id: super::super::identity::SCHEMA_CATALOG_CLASS_ID,
                ..
            }
        ));
        assert_eq!(mode, RelationLockMode::AccessShare);
        self.locks.acquire_scoped_relation(
            1,
            self.locks.shared_catalog_key(target),
            mode,
            (0, 1),
            &self.cancellation,
        )
    }
    fn refresh_shared_catalog(&self) -> Result<(), SQLError> {
        self.events.borrow_mut().push("locked_refresh");
        if let Some(schemas) = self.refreshes.borrow_mut().pop_front() {
            *self.schemas.borrow_mut() = schemas;
        }
        Ok(())
    }
    fn next_catalog_oid(&self) -> Result<u32, SQLError> {
        self.locks.catalog_oids().next_oid(None, || Ok(None))
    }
}
struct EmptyNames;
impl CreationRelationNames for EmptyNames {
    fn contains(&self, _: &RelationIdentity) -> bool {
        false
    }
}
impl GraphNamespaceRead for EmptyNames {
    fn names(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        Box::new(std::iter::empty())
    }
    fn contains(&self, _: &str) -> bool {
        false
    }
}
impl RoleReferenceNames for Fixture {
    fn outer_role(&self) -> uqa_sql::catalog::roles::RoleReference {
        self.current_role()
    }
    fn current_role(&self) -> RoleReference {
        self.events.borrow_mut().push("user");
        self.user.clone().into()
    }
    fn session_role(&self) -> RoleReference {
        panic!("creation authorization uses current role")
    }
}
impl RoleCatalogGuards for Fixture {
    fn role_definitions(&self) -> RoleDefinitionRead<'_> {
        Box::new(&self.roles)
    }
    fn role_memberships(&self) -> RoleMembershipRead<'_> {
        Box::new(&self.memberships)
    }
}
impl RelationCandidateState for Fixture {
    fn temporary_schema_name(&self) -> String {
        "pg_temp_42".into()
    }
    fn search_path(&self) -> SearchPathRead<'_> {
        Box::new(&self.path)
    }
}
impl SchemaPrivilegeCatalog for Fixture {
    fn refresh_namespace_catalog(&self) -> Result<(), SQLError> {
        panic!("creation preserves its own refresh envelope")
    }
    fn schemas(&self) -> SchemaRegistryRead<'_> {
        Box::new(self.schemas.borrow())
    }
    fn graphs(&self) -> Box<dyn GraphNamespaceRead + '_> {
        Box::new(EmptyNames)
    }
    fn temporary_namespace_oids(&self) -> Option<TemporaryNamespaceOids> {
        self.allocated.get().then_some(TemporaryNamespaceOids {
            namespace: 16_390,
            toast_namespace: 16_391,
        })
    }
    fn temporary_schema_name(&self) -> String {
        RelationCandidateState::temporary_schema_name(self)
    }
}
impl DatabasePrivilegeCatalog for Fixture {
    fn refresh_privilege_catalog(&self) -> Result<(), SQLError> {
        panic!("direct privilege checks do not refresh")
    }
    fn security(&self) -> DatabaseSecurityRead<'_> {
        Box::new(&self.database)
    }
}
impl uqa_sql::catalog::resolution::RelationKindCatalog for Fixture {
    fn bound_relation_catalog_kind(
        &self,
        _: &uqa_core::RelationIdentity,
        kind: uqa_sql::catalog::resolution::RelationKind,
    ) -> Result<uqa_sql::catalog::resolution::CatalogRelationKind, uqa_sql::SQLError> {
        Ok(kind.into())
    }
}

impl CreationRelationGuards for Fixture {
    fn named_type_exists(&self, _: &RelationIdentity) -> bool {
        false
    }
    fn tables(&self) -> Box<dyn CreationRelationNames + '_> {
        self.events.borrow_mut().push("table_names");
        Box::new(EmptyNames)
    }
    fn views(&self) -> Box<dyn CreationRelationNames + '_> {
        Box::new(EmptyNames)
    }
    fn sequences(&self) -> Box<dyn CreationRelationNames + '_> {
        Box::new(EmptyNames)
    }
    fn foreign_tables(&self) -> Box<dyn CreationRelationNames + '_> {
        Box::new(EmptyNames)
    }
    fn indexes(&self) -> Box<dyn CreationRelationNames + '_> {
        Box::new(EmptyNames)
    }
    fn composite_types(&self) -> Box<dyn CreationRelationNames + '_> {
        Box::new(EmptyNames)
    }
}
impl uqa_sql::catalog::security::default_acl::InitialPrivileges for Fixture {
    fn initial_acl(
        &self,
        _: uqa_core::catalog_role::RoleIdentity,
        _: Option<&str>,
        _: uqa_sql::ast::DefaultACLObject,
    ) -> Option<uqa_sql::catalog::security::default_acl::Entries> {
        None
    }
}
impl RelationCreationRuntime for Fixture {
    fn script_objects(&self) -> Option<crate::catalog::extensions::ScriptObjects<'_>> {
        None
    }
    fn placement_defaults(
        &self,
    ) -> uqa_sql::schema::table_creation::placement::RelationPlacementDefaults {
        uqa_sql::schema::table_creation::placement::RelationPlacementDefaults {
            tablespace: String::new(),
            access_method: uqa_sql::catalog::access_methods::HEAP.name.into(),
        }
    }

    fn relation_array_name(&self, _relation: &RelationIdentity, _array_oid: u32) -> Option<String> {
        None
    }
    fn displace_generated_array(&self, _identity: &RelationIdentity) -> Result<bool, SQLError> {
        Ok(false)
    }
    fn displace_relation_array(&self, _identity: &RelationIdentity) -> Result<bool, SQLError> {
        Ok(false)
    }
    fn synchronize_catalog_registries(&self) -> StorageBackendResult<()> {
        self.refresh("catalog")
    }
    fn synchronize_table_catalog(&self) -> StorageBackendResult<()> {
        self.refresh("tables")
    }
    fn synchronize_table_data(&self) -> StorageBackendResult<()> {
        self.refresh("data")
    }
    fn backend_transaction_is_deferred(&self) -> bool {
        self.events.borrow_mut().push("deferred");
        self.deferred
    }
    fn fence_catalog_writer_and_refresh_snapshot(&self) -> Result<(), SQLError> {
        self.events.borrow_mut().push("fence");
        if self.fail == Some("fence") {
            return Err(SQLError::Internal("writer fence failed".into()));
        }
        if self.publish_on_fence {
            self.schemas
                .borrow_mut()
                .insert("tenant".into(), BoundSchemaSecurity::bootstrap("tenant"))
                .unwrap();
        }
        Ok(())
    }
    fn create_temporary_namespace(&self) -> Result<(), SQLError> {
        self.events.borrow_mut().push("allocate");
        self.allocated.set(true);
        Ok(())
    }
}

#[test]
fn deferred_creation_retries_after_writer_fence_using_the_original_role() {
    let mut fixture = Fixture::new();
    fixture.publish_on_fence = true;
    assert_eq!(
        fixture.context().resolve_persistent_name("docs").unwrap(),
        "tenant.docs"
    );
    assert_eq!(
        &*fixture.events.borrow(),
        &["user", "catalog", "deferred", "fence", "catalog"]
    );
    assert!(!fixture.allocated.get());
}

#[test]
fn missing_creation_namespace_retries_only_once_and_preserves_fence_errors() {
    let mut fixture = Fixture::new();
    let error = fixture
        .context()
        .resolve_persistent_name("tenant.docs")
        .unwrap_err();
    assert!(
        matches!(error,SQLError::Routine {sqlstate,message} if sqlstate=="3F000" && message=="schema \"tenant\" does not exist")
    );
    assert_eq!(
        &*fixture.events.borrow(),
        &["user", "catalog", "deferred", "fence", "catalog"]
    );
    fixture.events.borrow_mut().clear();
    fixture.fail = Some("fence");
    let error = fixture
        .context()
        .resolve_persistent_name("docs")
        .unwrap_err();
    assert!(matches!(error,SQLError::Internal(message) if message=="writer fence failed"));
    assert_eq!(
        &*fixture.events.borrow(),
        &["user", "catalog", "deferred", "fence"]
    );
    fixture.events.borrow_mut().clear();
    fixture.fail = None;
    fixture.deferred = false;
    assert!(
        matches!(fixture.context().resolve_persistent_name("docs"),Err(SQLError::Routine {sqlstate,..}) if sqlstate=="3F000")
    );
    assert_eq!(&*fixture.events.borrow(), &["user", "catalog", "deferred"]);
}

#[test]
fn creation_refresh_failures_precede_namespace_reads_and_keep_call_specific_diagnostics() {
    let mut fixture = Fixture::new();
    fixture.fail = Some("data");
    let error = fixture
        .context()
        .resolve_index_table("tenant.docs")
        .unwrap_err();
    assert!(matches!(error,SQLError::Internal(message) if message=="load table data: data failed"));
    assert_eq!(&*fixture.events.borrow(), &["tables", "data"]);
    fixture.events.borrow_mut().clear();
    fixture.fail = Some("catalog");
    assert_eq!(
        fixture.context().api_name("docs").unwrap_err().to_string(),
        "refresh schema catalog: catalog failed"
    );
    assert_eq!(&*fixture.events.borrow(), &["catalog"]);
    fixture.events.borrow_mut().clear();
    fixture.fail = None;
    let error = fixture
        .context()
        .resolve_index_table("missing.docs")
        .unwrap_err();
    assert!(matches!(error,SQLError::Routine {sqlstate,..} if sqlstate=="3F000"));
    assert_eq!(&*fixture.events.borrow(), &["tables", "data", "catalog"]);
}

#[test]
fn temporary_creation_authorizes_before_syntax_and_allocates_only_after_validation() {
    let mut fixture = Fixture::new();
    fixture.user = "guest".into();
    fixture.database.acl = Some(Vec::new());
    assert!(
        matches!(fixture.context().temporary_name("bad.name.extra"),Err(SQLError::Routine {sqlstate,..}) if sqlstate=="42501")
    );
    assert!(!fixture.allocated.get());
    fixture.user = "uqa".into();
    assert!(matches!(
        fixture.context().temporary_name("bad.name.extra"),
        Err(SQLError::Unsupported(_))
    ));
    assert!(matches!(
        fixture.context().temporary_name("public.docs"),
        Err(SQLError::Unsupported(_))
    ));
    assert!(!fixture.allocated.get());
    assert_eq!(
        fixture.context().temporary_name("pg_temp.docs").unwrap(),
        "pg_temp_42.docs"
    );
    assert!(fixture.allocated.get());
    assert_eq!(fixture.events.borrow().last(), Some(&"allocate"));
}

mod lifetime;
mod relocation;

#[test]
fn object_creation_resolves_temporary_alias_and_explicit_search_path() {
    for name in ["pg_temp.f", "f"] {
        let mut fixture = Fixture::new();
        fixture.path = vec!["pg_temp".into(), "tenant".into()];
        assert_eq!(fixture.context().object_name(name).unwrap(), "pg_temp_42.f");
        assert!(fixture.allocated.get());
        assert_eq!(
            fixture.context().object_name("pg_temp_42.g").unwrap(),
            "pg_temp_42.g"
        );
        assert_eq!(
            fixture
                .events
                .borrow()
                .iter()
                .filter(|event| **event == "allocate")
                .count(),
            1
        );
    }
    let mut fixture = Fixture::new();
    fixture.user = "guest".into();
    fixture.database.acl = Some(Vec::new());
    let error = fixture.context().object_name("pg_temp.f").unwrap_err();
    assert_eq!(error.sqlstate(), Some("42501"));
    assert!(!fixture.allocated.get());
}
