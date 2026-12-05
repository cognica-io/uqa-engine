//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain table generations and lend live catalog guards to native GRANT execution.
use crate::{Engine, TableState};
use parking_lot::MappedRwLockReadGuard;
use std::sync::Arc;
use uqa_core::RelationIdentity;
use uqa_execution::catalog::security::{
    table_grants::context::{
        TableGrantContext, TableGrantInputs, TableGrantNotices, TableGrantPersistence,
        TableGrantRead, TableGrantRegistry, TableGrantState, TableSecurityWrite,
    },
    table_inquiry::TablePrivilegeState,
};
use uqa_sql::{
    catalog::{
        resolution::RelationResolution,
        security::{table_grants::targets::TableGrantResolution, BoundTableSecurity},
    },
    SQLError,
};
struct GrantTable {
    state: Arc<TableState>,
}
struct GrantTables<'a> {
    guard: MappedRwLockReadGuard<'a, crate::state::TableRegistryMap>,
}
impl TableGrantRegistry for Engine {
    fn tables(&self) -> Box<dyn TableGrantRead<'_> + '_> {
        Box::new(GrantTables {
            guard: self.storage.tables.read(),
        })
    }
}
impl<'a> TableGrantRead<'a> for GrantTables<'a> {
    fn keys(&self) -> Box<dyn Iterator<Item = &RelationIdentity> + '_> {
        Box::new(self.guard.keys())
    }
    fn retained(&self, relation: &RelationIdentity) -> Option<Box<dyn TableGrantState + 'a>> {
        self.guard
            .get(relation)
            .cloned()
            .map(|state| Box::new(GrantTable { state }) as Box<dyn TableGrantState + 'a>)
    }
}
impl TablePrivilegeState for GrantTable {
    fn row_security(&self) -> uqa_execution::catalog::security::table_inquiry::TablePolicies {
        self.state.row_security()
    }
    fn role_owner(&self) -> uqa_sql::catalog::roles::RoleIdentity {
        self.state.role_owner()
    }
    fn columns(&self) -> uqa_execution::catalog::security::table_inquiry::TableColumnsRead<'_> {
        Box::new(self.state.columns.read())
    }
    fn security(&self) -> BoundTableSecurity {
        self.state.security()
    }
    fn column_names(&self) -> Vec<String> {
        TablePrivilegeState::column_names(self.state.as_ref())
    }
}
impl TableGrantState for GrantTable {
    fn relation_oid(&self) -> u32 {
        self.state.relation_oids().relation
    }
    fn security_write(&self) -> TableSecurityWrite<'_> {
        Box::new(self.state.security.write())
    }
    fn persistence(&self) -> uqa_sql::ast::RelationPersistence {
        self.state.persistence
    }
}
impl TableGrantResolution for Engine {
    fn resolve_visible_relation_kind(&self, name: &str) -> Result<RelationResolution, SQLError> {
        Engine::resolve_visible_relation_kind(self, name)
    }
}
impl TableGrantNotices for Engine {
    fn notice(&self, notice: uqa_sql::SQLNotice) {
        self.push_sql_notice(notice);
    }
}
impl TableGrantPersistence for Engine {
    fn persist_relation_acl(
        &self,
        relation: &RelationIdentity,
        column: Option<&str>,
        entry: &uqa_storage::catalog::relation_acl::RelationAclTuple,
    ) -> uqa_storage::StorageBackendResult<()> {
        if let Some(catalog) = &self.storage.catalog {
            catalog.save_relation_acl(relation, column, entry)?;
        }
        Ok(())
    }
}
impl uqa_execution::catalog::identity::tuple_heap::RelationTupleAllocator for Engine {
    fn allocate_relation_tuple(
        &self,
        kind: uqa_execution::catalog::identity::tuple_heap::RelationTupleKind,
    ) -> uqa_storage::StorageBackendResult<uqa_core::TupleLocation> {
        let (durable, serialized) = self.catalog_tuple_storage();
        self.row_locks
            .relation_heaps()
            .allocate(kind, durable, serialized)
    }
}
impl TableGrantInputs for Engine {
    fn table_grant_context(&self) -> TableGrantContext<'_> {
        TableGrantContext {
            parameters: self,
            large_objects: self.large_object_context(),
            writer: self,
            bindings: self,
            locks: self,
            shared_locks: self,
            rows: self,
            system: self,
            resolution: self,
            namespaces: self,
            names: self,
            roles: self,
            registry: self,
            tables: self,
            views: self,
            foreign: self,
            acls: self,
            catalog: self.storage.catalog.as_deref(),
            changes: self,
            notices: self,
            sequences: self.sequence_privilege_context(),
        }
    }
}

impl uqa_execution::catalog::security::parameters::ParameterGrantState for Engine {
    fn parameter_grants(&self) -> uqa_sql::catalog::security::parameters::ParameterGrants {
        self.durable.parameter_grants.read().clone()
    }
    fn parameter_grants_write(
        &self,
    ) -> Box<
        dyn std::ops::DerefMut<Target = uqa_sql::catalog::security::parameters::ParameterGrants>
            + '_,
    > {
        Box::new(self.durable.parameter_grants.write())
    }
    fn check_parameter_grant_target(&self, name: &str) -> Result<(), SQLError> {
        if self
            .session_execution_view()
            .resolve_parameter(name)
            .is_some()
        {
            return Ok(());
        }
        uqa_sql::semantics::parameters::custom::check_assignable_custom_name(
            name,
            self.session.parameters.lock().reserved_prefixes(),
        )
    }
    fn parameter_grant_control(
        &self,
    ) -> Result<uqa_storage::read_control::StorageReadControl, SQLError> {
        self.query_retention_control()
    }
}
