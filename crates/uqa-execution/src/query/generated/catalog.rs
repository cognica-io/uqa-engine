//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A generated expression can use its selected immutable catalog operations
//! without acquiring a session or exposing a dynamic routine callback.

use crate::query::NoticeQueue;
use std::sync::Arc;
use uqa_core::{
    memory::{Produced, ProductionControl, RetainedValue},
    Value,
};
use uqa_sql::{
    ast::FunctionBinding,
    catalog::{builtin_routines::CatalogScalar, text_search::definitions::TextSearchDefinitions},
    expr::EngineHook,
    SQLError,
};

/// The expression binds the configuration OID. Its mappings remain live across
/// cursor fetches, even while the table scan retains its original row snapshot.
pub trait TextSearchSource: Send + Sync {
    fn search_definitions(&self) -> RetainedValue<TextSearchDefinitions>;
}

impl TextSearchSource for RetainedValue<TextSearchDefinitions> {
    fn search_definitions(&self) -> RetainedValue<TextSearchDefinitions> {
        self.clone()
    }
}

pub trait GeneratedColumnCatalog: Sync {
    fn generated_catalog(&self) -> GeneratedCatalog;
}

#[derive(Clone)]
pub struct GeneratedCatalog {
    pub source: Arc<dyn TextSearchSource>,
    pub notices: Arc<NoticeQueue>,
}

impl Default for GeneratedCatalog {
    fn default() -> Self {
        Self {
            source: Arc::new(RetainedValue::<TextSearchDefinitions>::default()),
            notices: Arc::default(),
        }
    }
}

impl GeneratedColumnCatalog for GeneratedCatalog {
    fn generated_catalog(&self) -> GeneratedCatalog {
        self.clone()
    }
}

pub(super) struct GeneratedCalls<'a>(pub(super) &'a dyn GeneratedColumnCatalog);

impl EngineHook for GeneratedCalls<'_> {
    fn call_bound_builtin_function_with_control(
        &self,
        binding: &FunctionBinding,
        arguments: &[(Option<String>, Value)],
        control: &ProductionControl<'_>,
    ) -> Option<Result<Produced<Value>, SQLError>> {
        let operation @ (CatalogScalar::ToTSVector | CatalogScalar::ToTSQuery) =
            CatalogScalar::for_call(&binding.name, Some(binding))?
        else {
            return None;
        };
        Some(super::super::scalar_functions::text_search(
            self.0,
            operation,
            arguments.iter().map(|(_, value)| value),
            control,
        ))
    }

    fn call_bound_builtin_function(
        &self,
        binding: &FunctionBinding,
        arguments: &[(Option<String>, Value)],
    ) -> Option<Result<Value, SQLError>> {
        self.call_bound_builtin_function_with_control(
            binding,
            arguments,
            &ProductionControl::uncontrolled(),
        )
        .map(|result| {
            result.map(|value| value.into_uncontrolled().expect("ordinary generated value"))
        })
    }

    fn nextval(&self, _: &str) -> Result<i64, SQLError> {
        Err(SQLError::Internal(
            "generated expressions cannot advance a sequence".into(),
        ))
    }

    fn currval(&self, _: &str) -> Result<i64, SQLError> {
        Err(SQLError::Internal(
            "generated expressions cannot read a sequence".into(),
        ))
    }

    fn setval(&self, _: &str, _: i64, _: bool) -> Result<i64, SQLError> {
        Err(SQLError::Internal(
            "generated expressions cannot change a sequence".into(),
        ))
    }
}
