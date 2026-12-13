//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog projection inputs assembled at a statement boundary.

mod view_schema;

use super::cache::RegtypeOutputCache;
use super::security::{
    schema::{role_has_schema_privilege, SchemaACLPrivilege},
    BoundSchemaSecurity,
};
use super::services::{
    CatalogExpressionEvaluation, CatalogNamespace, CatalogSession, CatalogSnapshotSource,
    RelationCounts, ViewCatalogCapabilities,
};
use super::{CatalogReadView, RelationLookupMode, RelationNameResolution, RelationResolution};
use uqa_sql::catalog::resolution::RelationKind;
use uqa_sql::catalog::roles::identity::RoleSubject;
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::routines::RoutineResolution;
use uqa_sql::{ColumnType, SQLError};

#[derive(Clone, Copy)]
pub struct CatalogContext<'a> {
    pub catalog: &'a dyn CatalogSnapshotSource,
    pub session: &'a dyn CatalogSession,
    pub namespaces: &'a dyn CatalogNamespace,
    pub routines: &'a dyn RoutineResolution,
    pub expressions: &'a dyn CatalogExpressionEvaluation,
    pub counts: &'a dyn RelationCounts,
    pub views: &'a dyn ViewCatalogCapabilities,
    pub locks: &'a crate::row_locks::RowLockManager,
    pub cache: &'a RegtypeOutputCache,
}

impl CatalogContext<'_> {
    pub fn catalog_read_view(&self) -> CatalogReadView {
        self.catalog.catalog_snapshot()
    }
    pub fn session_execution_view(&self) -> &dyn CatalogSession {
        self.session
    }
    pub fn current_schema_names(&self, implicit: bool) -> Result<Vec<String>, SQLError> {
        let catalog = self.catalog.refreshed_catalog_snapshot()?;
        self.namespaces
            .current_schema_names_with_catalog(&catalog, implicit)
    }
    pub fn current_schema_name(&self) -> Result<Option<String>, SQLError> {
        Ok(super::namespaces::current_schema_name(
            &self.catalog.refreshed_catalog_snapshot()?,
            &self.session.relation_name_resolution(),
            &self.current_role(),
        ))
    }
    pub fn current_role(&self) -> RoleReference {
        self.session.current_role()
    }
    pub fn search_path_contains(&self, schema: &str) -> bool {
        self.session
            .relation_name_resolution()
            .search_path()
            .iter()
            .any(|name| name == schema)
    }
    pub fn stored_view_schema_with_catalog(
        &self,
        view: &super::view::StoredView,
        catalog: CatalogReadView,
        resolution: RelationNameResolution,
    ) -> Result<crate::RowSchema, SQLError> {
        view.row_schema(self.routines, std::sync::Arc::new(catalog), resolution)
    }
    pub fn table_doc_count(&self, name: &str) -> Result<u64, SQLError> {
        self.counts.table_doc_count(name)
    }
    pub fn table_column_statistics(
        &self,
        name: &str,
    ) -> Result<Vec<super::services::CatalogColumnStatistic>, SQLError> {
        self.counts.table_column_statistics(name)
    }
    pub fn index_column_statistics(
        &self,
        table: &str,
        identity: &[u8; 16],
        attribute_names: &[String],
    ) -> Result<Vec<super::services::CatalogColumnStatistic>, SQLError> {
        self.counts
            .index_column_statistics(table, identity, attribute_names)
    }
    pub fn resolve_bound_relation_kind(&self, name: &str) -> Result<RelationResolution, SQLError> {
        let mut resolution = self.session.relation_name_resolution();
        resolution.set_lookup_mode(RelationLookupMode::Bound);
        self.catalog_read_view()
            .relation_kind_resolution(&resolution, name)
    }
    pub fn try_resolve_visible_relation_kind(
        &self,
        name: &str,
    ) -> Result<Option<(String, RelationKind)>, SQLError> {
        let mut resolution = self.session.relation_name_resolution();
        resolution.set_lookup_mode(RelationLookupMode::Dynamic);
        self.catalog
            .refreshed_catalog_snapshot()?
            .relation_kind_resolution(&resolution, name)
            .map(RelationResolution::into_found)
    }
    pub fn relation_kind_at(&self, name: &str) -> Result<Option<RelationKind>, SQLError> {
        Ok(self
            .resolve_bound_relation_kind(name)?
            .into_found()
            .map(|(_, kind)| kind))
    }
    pub fn sequence_object_id(&self, name: &str) -> Result<Option<[u8; 16]>, SQLError> {
        let relation =
            uqa_core::RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
        Ok(self
            .catalog_read_view()
            .snapshot()
            .definitions
            .sequences
            .object_id(&relation)
            .copied())
    }
    /// Resolve a user-defined type or its generated array name. An unqualified name uses the first search-path schema that defines any type with that name.
    pub fn resolve_user_type(&self, name: &str) -> Option<ColumnType> {
        let names = uqa_sql::compiler::parse_regobject_name(name)?;
        let catalog = self.catalog_read_view();
        let in_schema = |schema: &str, local: &str| {
            super::projection::catalog_user_type_name_with_control(
                &catalog,
                schema,
                local,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )
            .expect("ordinary user type projection cannot be cancelled or limited")
            .map(|ty| {
                ty.into_uncontrolled()
                    .expect("ordinary user type projection")
            })
        };
        if let [schema, local] = names.as_slice() {
            return in_schema(schema, local);
        }
        let [local] = names.as_slice() else {
            return None;
        };
        self.session
            .relation_name_resolution()
            .search_path()
            .iter()
            .find_map(|schema| in_schema(schema, local))
    }
    pub fn schema_security_for_privilege(&self, schema: &str) -> Option<BoundSchemaSecurity> {
        self.schema_security_in(&self.catalog_read_view(), schema)
    }
    pub fn require_namespace_usage_with_control(
        &self,
        schema: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let catalog = self.catalog_read_view();
        let temporary = self.session.temporary_schema_name();
        if !super::selection_work::inline(super::namespaces::namespace_schema_exists_with_work(
            &catalog,
            &temporary,
            schema,
            control,
            &mut (),
        ))? {
            return Err(
                uqa_sql::catalog::resolution::creation::missing_creation_schema(Some(
                    schema.into(),
                )),
            );
        }
        super::namespaces::require_schema_privilege_with_control(
            &catalog,
            &temporary,
            schema,
            &self.current_role(),
            SchemaACLPrivilege::Usage,
            control,
        )
    }
    fn schema_security_in(
        &self,
        catalog: &CatalogReadView,
        schema: &str,
    ) -> Option<BoundSchemaSecurity> {
        super::namespaces::schema_security(catalog, &self.session.temporary_schema_name(), schema)
    }
    pub fn require_schema_privilege(
        &self,
        schema: &str,
        role: &(impl RoleSubject + ?Sized),
        privilege: SchemaACLPrivilege,
    ) -> Result<(), SQLError> {
        let catalog = self.catalog_read_view();
        let definitions = &catalog.snapshot().definitions;
        if self
            .schema_security_in(&catalog, schema)
            .map(|security| {
                security
                    .resolve(&definitions.roles)
                    .map_err(SQLError::Internal)
            })
            .transpose()?
            .is_some_and(|security| {
                role_has_schema_privilege(
                    &security,
                    role,
                    privilege,
                    &definitions.roles,
                    definitions,
                )
            })
        {
            return Ok(());
        }
        Err(SQLError::Routine {
            sqlstate: "42501".into(),
            message: format!("permission denied for schema {schema}"),
        })
    }
}

impl CatalogContext<'_> {
    /// Lock a visible relation and validate the currently selected kind on every resolution attempt.
    pub(crate) fn bind_ddl_source(
        &self,
        locks: &dyn crate::row_locks::binding::RelationLockSession,
        relations: &dyn crate::row_locks::binding::RelationLockCatalog,
        requested: &str,
        mode: crate::row_locks::RelationLockMode,
        control: &uqa_core::memory::ProductionControl<'_>,
        mut validate: impl FnMut(&uqa_core::RelationIdentity, RelationKind) -> Result<(), SQLError>,
    ) -> Result<(uqa_core::RelationIdentity, RelationKind), SQLError> {
        use crate::row_locks::binding::{bind_relation, RelationBinding};
        use uqa_core::RelationIdentity;
        let binding = bind_relation(
            locks,
            mode,
            false,
            || {
                let (name, kind) = self
                    .try_resolve_visible_relation_kind(requested)?
                    .ok_or_else(|| SQLError::UnknownTable(requested.into()))?;
                let identity =
                    RelationIdentity::from_legacy_name(&name).map_err(SQLError::Internal)?;
                let object_id = relations.relation_object_id_with_control(&name, control)?;
                Ok(Some(RelationBinding {
                    name,
                    object_id,
                    value: (identity, kind),
                }))
            },
            |binding| validate(&binding.value.0, binding.value.1),
        )?;
        binding
            .map(|row| row.value)
            .ok_or_else(|| SQLError::UnknownTable(requested.into()))
    }
}
