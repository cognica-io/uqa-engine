//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Durable domain identities and catalog publication.

use uqa_sql::ast::ColumnType;
use uqa_storage::CatalogFacade;

use crate::{Engine, SQLError, StorageBackendResult};

pub(crate) use uqa_sql::catalog::domain::StoredDomain;

impl Engine {
    pub(crate) fn try_column_insert_default_expr(
        &self,
        table: &str,
        column: &str,
    ) -> StorageBackendResult<Option<uqa_sql::ast::Expr>> {
        if let Some(default) = self.column_default_expr_in_execution(table, column)? {
            return Ok(Some(default));
        }
        let columns = self.describe_table_in_execution(table)?.unwrap_or_default();
        let Some(column) = columns.iter().find(|definition| definition.name == column) else {
            return Ok(None);
        };
        Ok(
            uqa_sql::catalog::domain::type_default_expression(self, &column.ty).or_else(|| {
                matches!(column.ty, ColumnType::Domain { .. })
                    .then_some(uqa_sql::ast::Expr::Literal(uqa_core::Value::Null))
            }),
        )
    }
    pub(crate) fn domain_by_oid(&self, oid: u32) -> Option<StoredDomain> {
        self.durable
            .domains
            .read()
            .values()
            .find(|domain| domain.oid == oid)
            .cloned()
    }

    pub(crate) fn restore_domains_from_catalog(
        &self,
        catalog: &dyn CatalogFacade,
        allow_migration: bool,
    ) -> StorageBackendResult<uqa_execution::catalog::domain::DomainRestoreState> {
        let restored = uqa_execution::catalog::domain::restore(
            catalog,
            &self.durable.roles.read(),
            allow_migration,
        )?;
        *self.durable.domains.write() = restored.registry;
        Ok(restored.state)
    }

    pub(crate) fn finish_domain_restoration(
        &self,
        catalog: &dyn CatalogFacade,
        state: uqa_execution::catalog::domain::DomainRestoreState,
    ) -> StorageBackendResult<()> {
        if let Some(registry) = uqa_execution::catalog::domain::finish_restore(
            catalog,
            &self.restored_catalog_read_view(),
            &self.session_execution_view().relation_name_resolution(),
            state,
        )? {
            *self.durable.domains.write() = registry;
        }
        Ok(())
    }
}

impl uqa_sql::catalog::domain::DomainCatalog for Engine {
    fn base_type_default(&self, reference: &uqa_sql::ast::BaseTypeReference) -> Option<String> {
        self.catalog_read_view()
            .shells()
            .find(|ty| ty.oid == reference.oid && ty.object_id == reference.object_id)
            .and_then(|ty| ty.definition.as_ref()?.default.clone())
    }

    fn domain_by_oid_with_control(
        &self,
        oid: u32,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<StoredDomain>>, SQLError> {
        uqa_sql::catalog::domain::find_domain_by_oid(
            self.durable.domains.read().values(),
            oid,
            control,
        )?
        .map(|domain| domain.clone_with_control(control))
        .transpose()
    }

    fn domain_by_oid(&self, oid: u32) -> Option<StoredDomain> {
        Engine::domain_by_oid(self, oid)
    }
}
