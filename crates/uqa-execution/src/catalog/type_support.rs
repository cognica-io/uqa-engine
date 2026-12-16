//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction and procedure selection shared by casts and language transforms.

mod binding;
use super::context::CatalogContext;
use crate::schema::{deletion::CatalogRemovalInputs, types::TypeLifecycleContext};
pub(super) use binding::{routine, Usage};
use uqa_sql::{
    catalog::{casts::Casts, transforms::Transforms},
    routines::declaration::RoutineTypeCatalog,
    SQLError,
};
use uqa_storage::CatalogFacade;

pub trait TypeSupportPublication {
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
