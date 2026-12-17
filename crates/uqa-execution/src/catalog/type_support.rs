//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction and procedure selection shared by casts and language transforms.

mod binding;
use super::context::CatalogContext;
use crate::schema::{deletion::CatalogRemovalInputs, types::TypeLifecycleContext};
pub(super) use binding::{operator_routine, routine, Usage};
use uqa_sql::{
    catalog::{casts::Casts, transforms::Transforms},
    routines::declaration::RoutineTypeCatalog,
    SQLError,
};
use uqa_storage::CatalogFacade;

pub trait TypeSupportPublication {
    fn index_support(&self) -> uqa_sql::catalog::index::operator_families::declared::IndexSupport;
    fn operators(&self) -> uqa_sql::catalog::operators::declared::Operators;
    fn publish_index_support(
        &self,
        index_support: uqa_sql::catalog::index::operator_families::declared::IndexSupport,
    );
    fn publish_operators(&self, operators: uqa_sql::catalog::operators::declared::Operators);
    fn casts(&self) -> Casts;
    fn publish_casts(&self, casts: Casts);
    fn transforms(&self) -> Transforms;
    fn support_catalog(&self) -> Option<&dyn CatalogFacade>;
    fn publish_transforms(&self, transforms: Transforms);
}

pub struct TypeSupportContext<'a> {
    pub types: TypeLifecycleContext<'a>,
    pub catalog: CatalogContext<'a>,
    pub routine_types: &'a dyn RoutineTypeCatalog,
    pub routine_names: &'a dyn uqa_sql::routines::lifecycle::names::RoutineNameCatalog,
    pub publication: &'a dyn TypeSupportPublication,
    pub deletion: &'a dyn CatalogRemovalInputs,
}

pub type TypeSupportWrite<'a> =
    Box<dyn FnOnce(&TypeSupportContext<'_>) -> Result<(), SQLError> + 'a>;
pub trait TypeSupportTransactions {
    fn with_type_support_write(&self, write: TypeSupportWrite<'_>) -> Result<(), SQLError>;
}

pub(super) fn error(state: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: state.into(),
        message: message.into(),
    }
}

impl super::CatalogReadView {
    pub fn support_binding(
        &self,
        oid: u32,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<uqa_sql::ast::FunctionBinding>, SQLError> {
        if let Some(builtin) = uqa_sql::catalog::builtin_routines::builtin_routine_identity(oid) {
            return uqa_sql::ast::FunctionBinding::catalog_procedure(builtin, control);
        }
        let function = self
            .sql_function_by_oid(oid)?
            .ok_or_else(|| SQLError::Internal(format!("cache lookup failed for function {oid}")))?;
        function.catalog_binding(None, control)
    }
}
