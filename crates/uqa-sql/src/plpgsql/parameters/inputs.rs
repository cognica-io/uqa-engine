//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Invocation parameters retain selected values, types and lazy diagnostics under their producer.

use super::{PLpgSQLVariableReference, VariableResolver};
use crate::{SQLError, SQLParam};
use uqa_core::memory::{Produced, ProductionControl};

impl PLpgSQLVariableReference {
    pub fn read_with_control(
        &self,
        resolver: &mut dyn VariableResolver,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<SQLParam>, SQLError> {
        let input = resolver
            .resolve_input_with_control(self, control)?
            .ok_or_else(|| {
                SQLError::Internal("prepared PL/pgSQL variable no longer resolves".into())
            })?;
        let (input, memory) = input.into_parts();
        Ok(control.finish(input.parameter, memory)?)
    }
}

pub use uqa_sql_types::params::parameter_type_mismatch_with_control;
