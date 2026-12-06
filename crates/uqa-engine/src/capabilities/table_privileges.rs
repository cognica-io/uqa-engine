//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lend relation registries and retained table generations to privilege inquiry.

use crate::{Engine, TableState};
use parking_lot::MappedRwLockReadGuard;
use std::sync::Arc;
use uqa_core::RelationIdentity;
use uqa_execution::catalog::security::table_inquiry::{
    PrivilegeForeignSecurityRead, PrivilegeForeignTablesRead, PrivilegeViewsRead,
    TablePrivilegeContext, TablePrivilegeRead, TablePrivilegeRegistry, TablePrivilegeState,
};
use uqa_sql::catalog::security::BoundTableSecurity;
use uqa_storage::StorageBackendResult;

struct TablePrivilegeGuard<'a>(MappedRwLockReadGuard<'a, crate::state::TableRegistryMap>);
impl TablePrivilegeRead for TablePrivilegeGuard<'_> {
    fn security_entries(
        &self,
    ) -> Box<dyn Iterator<Item = (RelationIdentity, BoundTableSecurity)> + '_> {
        Box::new(
            self.0
                .iter()
                .map(|(relation, table)| (relation.clone(), table.security())),
        )
    }
    fn keys(&self) -> Box<dyn Iterator<Item = &RelationIdentity> + '_> {
        Box::new(self.0.keys())
    }
    fn get(&self, relation: &RelationIdentity) -> Option<&dyn TablePrivilegeState> {
        self.0
            .get(relation)
            .map(|table| table.as_ref() as &dyn TablePrivilegeState)
    }
    fn retained(&self, relation: &RelationIdentity) -> Option<Arc<dyn TablePrivilegeState>> {
        self.0
            .get(relation)
            .cloned()
            .map(|table| table as Arc<dyn TablePrivilegeState>)
    }
}
impl TablePrivilegeState for TableState {
    fn row_security(&self) -> uqa_execution::catalog::security::table_inquiry::TablePolicies {
        self.row_security.snapshot()
    }
    fn role_owner(&self) -> uqa_sql::catalog::roles::RoleIdentity {
        self.role_owner()
    }
    fn columns(&self) -> uqa_execution::catalog::security::table_inquiry::TableColumnsRead<'_> {
        Box::new(self.columns.read())
    }
    fn security(&self) -> BoundTableSecurity {
        self.security()
    }
    fn security_snapshot_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<
        uqa_core::memory::Produced<
            uqa_sql::catalog::table_metadata::SharedTableMetadata<BoundTableSecurity>,
        >,
        uqa_sql::SQLError,
    > {
        Ok(control.finish(self.security.snapshot(), control.empty_reservation())?)
    }
    fn with_columns_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
        read: &mut dyn FnMut(&[uqa_sql::ast::ColumnDef]) -> Result<(), uqa_sql::SQLError>,
    ) -> Result<(), uqa_sql::SQLError> {
        control.check()?;
        read(&self.columns.read())?;
        Ok(control.check()?)
    }
    fn column_names(&self) -> Vec<String> {
        self.columns
            .read()
            .iter()
            .map(|column| column.name.clone())
            .collect()
    }
}
impl TablePrivilegeRegistry for Engine {
    fn refresh_tables(&self) -> StorageBackendResult<()> {
        self.synchronize_table_catalog()
    }
    fn refresh_catalog(&self) -> StorageBackendResult<()> {
        self.synchronize_catalog_registries()
    }
    fn retained_table_with_control(
        &self,
        relation: &RelationIdentity,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<Arc<dyn TablePrivilegeState>>, uqa_sql::SQLError> {
        control.check()?;
        Ok(self
            .storage
            .tables
            .read()
            .get(relation)
            .cloned()
            .map(|table| table as Arc<dyn TablePrivilegeState>))
    }
    fn tables(&self) -> Box<dyn TablePrivilegeRead + '_> {
        Box::new(TablePrivilegeGuard(self.storage.tables.read()))
    }
    fn views(&self) -> PrivilegeViewsRead<'_> {
        Box::new(self.durable.views.read())
    }
    fn foreign_catalog(&self) -> uqa_execution::catalog::foreign::reads::ForeignCatalogRead<'_> {
        Box::new(self.durable.foreign_catalog.read())
    }
    fn foreign_tables(&self) -> PrivilegeForeignTablesRead<'_> {
        Box::new(self.durable.foreign_catalog.tables())
    }
    fn foreign_security(&self) -> PrivilegeForeignSecurityRead<'_> {
        Box::new(self.durable.foreign_catalog.security())
    }
}
impl Engine {
    pub(crate) fn table_privilege_context(&self) -> TablePrivilegeContext<'_> {
        TablePrivilegeContext {
            names: self,
            roles: self,
            sequences: self.sequence_privilege_inquiry(),
            catalog: self.catalog_execution(),
            registry: self,
            snapshots: self,
        }
    }
}

impl uqa_sql::catalog::security::system_relations::SystemRelationSecurityCatalog for Engine {
    fn system_relation_securities(
        &self,
    ) -> uqa_sql::catalog::security::system_relations::SystemRelationSecurityRead<'_> {
        Box::new(self.durable.system_relation_security.read())
    }
}
impl uqa_execution::catalog::security::system_relations::SystemRelationSecurityState for Engine {
    fn system_relation_securities_write(
        &self,
    ) -> Box<
        dyn std::ops::DerefMut<
                Target = uqa_sql::catalog::security::system_relations::SystemRelationSecurities,
            > + '_,
    > {
        Box::new(self.durable.system_relation_security.write())
    }
}
