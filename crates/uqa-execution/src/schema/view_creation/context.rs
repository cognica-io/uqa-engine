//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! View creation inputs and live transaction, binding, and owner scopes.
use super::super::{
    ctas::TableAsQuerySource,
    publication::dependencies::CatalogPublicationChanges,
    view_alteration::{ViewAlterAccess, ViewAlterCatalog},
};
use crate::catalog::view::{StoredView, ViewIdentityAllocation, ViewPublication};
use uqa_sql::{
    catalog::regrole_dependencies::StoredRegroleResolver, plan::QueryPlan,
    routines::RoutineResolution, schema::relation_alteration::RelationAlterNames,
    semantics::view_rewrite::context::ViewRewriteContext, RowSchema, SQLError, SQLParam, SQLResult,
};
use uqa_storage::StorageBackendResult;

pub trait ViewCreationCatalog:
    ViewIdentityAllocation + crate::row_locks::binding::RelationLockCatalog
{
    fn synchronize(&self) -> StorageBackendResult<()>;
}
pub trait ViewPlanBinding {
    fn lock_relations(&self, plan: &QueryPlan) -> Result<(), SQLError>;
    fn bind_relations(&self, plan: &mut QueryPlan) -> Result<bool, SQLError>;
    fn bind_routines(
        &self,
        plan: &mut QueryPlan,
        params: &[SQLParam],
    ) -> Result<RowSchema, SQLError>;
    /// Record the user-defined types that the plan casts to by identity.
    fn bind_type_identities(&self, plan: &mut QueryPlan) -> Result<(), SQLError>;
    /// Record each call's input collation in a query whose routines are bound, as a view stored by an earlier release lacks them.
    fn assign_input_collations(&self, plan: &mut QueryPlan) -> Result<(), SQLError>;
}
pub trait MaterializedViewAccess {
    fn check_table_maintenance(
        &self,
        relation: &uqa_core::RelationIdentity,
    ) -> Result<(), SQLError>;
    fn ensure_maintenance(&self, name: &str, view: &StoredView) -> Result<(), SQLError>;
}
pub type ViewOwnerQuery<'a> =
    Box<dyn FnOnce(&dyn TableAsQuerySource) -> Result<SQLResult, SQLError> + 'a>;
pub trait ViewQueryOwners {
    fn with_owner(
        &self,
        owner: &uqa_sql::catalog::roles::RoleReference,
        operation: ViewOwnerQuery<'_>,
    ) -> Result<SQLResult, SQLError>;
}
pub struct ViewCreationContext<'a> {
    pub catalog: &'a dyn ViewCreationCatalog,
    pub identities: crate::catalog::identity::CatalogIdentityReservationContext<'a>,
    pub locks: &'a dyn crate::row_locks::binding::RelationDefinitionSession,
    pub views: &'a dyn ViewAlterCatalog,
    pub namespace: crate::schema::namespaces::relations::RelationCreationContext<'a>,
    pub names: &'a dyn RelationAlterNames,
    pub owners: &'a dyn ViewAlterAccess,
    pub access: &'a dyn MaterializedViewAccess,
    pub bindings: &'a dyn ViewPlanBinding,
    pub routines: &'a dyn RoutineResolution,
    pub regroles: &'a dyn StoredRegroleResolver,
    /// Resolves the objects the query's `reg*` constants name, as their input functions resolve them when the view is defined.
    pub aliases: &'a dyn uqa_sql::schema::dependencies::oid_alias::OidAliasInput,
    pub rewrite: ViewRewriteContext<'a>,
    pub queries: &'a dyn TableAsQuerySource,
    pub query_owners: &'a dyn ViewQueryOwners,
    pub publication: &'a dyn ViewPublication,
    pub changes: &'a dyn CatalogPublicationChanges,
    pub notices: &'a crate::query::NoticeQueue,
}
pub type ViewCreationWrite<'a> =
    Box<dyn FnOnce(&ViewCreationContext<'_>) -> Result<(), SQLError> + 'a>;
pub type MaterializedViewWrite<'a> =
    Box<dyn FnOnce(&ViewCreationContext<'_>) -> Result<Option<u64>, SQLError> + 'a>;
pub trait ViewCreationTransactions {
    fn explain_existing_target(&self, name: &str, if_not_exists: bool) -> Result<bool, SQLError>;
    fn with_view_creation(&self, write: ViewCreationWrite<'_>) -> Result<(), SQLError>;
    fn with_materialized_view_creation(
        &self,
        write: MaterializedViewWrite<'_>,
    ) -> Result<Option<u64>, SQLError>;
}
