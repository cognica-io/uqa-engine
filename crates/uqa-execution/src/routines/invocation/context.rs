//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Invocation inputs retain the caller's live state without exposing an engine.
use crate::routines::RoutineContext;
use uqa_sql::{
    plpgsql::VariableConflict,
    routines::{
        compilation::RoutineParserCatalog, declaration::RoutineTypeCatalog,
        resolution::RoutineOverloadContext, security::RoutineExecutionAuthority, RoutineResolution,
    },
    SQLError,
};
pub trait RoutineInvocationState {
    fn finish(&mut self);
}
/// A trigger depends on its row descriptor. Regular calls depend on the resolved input collation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PLpgSQLCall {
    Routine(Option<u32>),
    Trigger(Option<i64>),
}

pub trait RoutineInvocationSession {
    fn database_identity(&self) -> Result<uqa_core::catalog_identity::DatabaseId, SQLError>;
    fn function_statistics(
        &self,
    ) -> Option<(
        crate::cumulative::StatisticsView<'_>,
        uqa_sql::semantics::parameters::statistics::FunctionTracking,
    )>;
    fn plpgsql_body(
        &self,
        function: &uqa_sql::routines::SQLUserFunction,
        definition: &uqa_sql::ast::CreateFunction,
        call: PLpgSQLCall,
    ) -> Result<uqa_sql::routines::SharedRoutineBody, SQLError>;
    fn depth_limit(&self) -> usize;
    fn state_guard(
        &self,
        configured: bool,
        security_definer: bool,
    ) -> Box<dyn RoutineInvocationState + '_>;
    fn set_current_user(&self, user: uqa_core::catalog_role::RoleIdentity) -> Result<(), SQLError>;
    fn set_configured_parameter(&self, name: &str, value: &str) -> Result<(), SQLError>;
    /// The `plpgsql.variable_conflict` setting a `PL/pgSQL` body compiled now takes, with the language's library loaded as its call handler loads it.
    fn plpgsql_variable_conflict(&self) -> VariableConflict;
}
pub struct RoutineInvocationContext<'a> {
    pub input_collation: Option<u32>,
    pub packages: &'a crate::catalog::extensions::runtime::ExtensionRegistry,
    pub runtime: RoutineContext<'a>,
    pub session: &'a dyn RoutineInvocationSession,
    pub lookup: &'a dyn RoutineResolution,
    pub overloads: RoutineOverloadContext<'a>,
    pub types: &'a dyn RoutineTypeCatalog,
    pub authority: &'a dyn RoutineExecutionAuthority,
}

impl RoutineInvocationContext<'_> {
    pub(super) fn with_input_collation(&self, input_collation: Option<u32>) -> Self {
        Self {
            input_collation,
            ..*self
        }
    }

    pub(super) fn with_production_control<'a>(
        &'a self,
        control: uqa_core::memory::ProductionControl<'a>,
    ) -> RoutineInvocationContext<'a> {
        RoutineInvocationContext {
            runtime: RoutineContext {
                planning: Some(control),
                ..self.runtime
            },
            ..*self
        }
    }
}

#[derive(Clone, Copy)]
pub struct RoutineCallRetention<'a> {
    pub descriptions: &'a uqa_sql::routines::invocation::descriptions::RoutineCallDescriptions,
    pub scope: &'a dyn Fn() -> Option<
        uqa_sql::routines::invocation::descriptions::RoutineDescriptionScope,
    >,
    pub control: uqa_core::memory::ProductionControl<'a>,
}
pub struct AnonymousBlockContext<'a> {
    pub runtime: RoutineContext<'a>,
    pub session: &'a dyn RoutineInvocationSession,
    pub types: &'a dyn RoutineTypeCatalog,
    pub parsers: &'a dyn RoutineParserCatalog,
}
