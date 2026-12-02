//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable table-call inputs shared by separately evaluated outer rows.

use super::{FunctionRows, TableFunctionCall};
use crate::query::set_projection::SetFunctionRuntime;
use crate::scalar::PreparedExpressions;
use std::sync::Arc;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    ast::FunctionBinding, routines::invocation::descriptions::RoutineCallDescriptions, SQLError,
    SQLParam, ScalarExpr,
};

pub(in crate::query::sources) type FunctionArguments =
    PreparedExpressions<Produced<Vec<ScalarExpr>>>;
pub(super) type SharedFunctionCall = Arc<Produced<PreparedFunctionCall>>;

pub(in crate::query::sources) fn prepare_function_arguments(
    arguments: &[ScalarExpr],
    control: &ProductionControl<'_>,
    mut prepare: impl FnMut(&ScalarExpr) -> Result<Produced<ScalarExpr>, SQLError>,
) -> Result<FunctionArguments, SQLError> {
    let mut output = ProductionVec::new(*control);
    output.reserve(arguments.len())?;
    for argument in arguments {
        output.push_produced(prepare(argument)?)?;
    }
    PreparedExpressions::produced_scalars(output.finish()?, control)
}

pub(super) struct PreparedFunctionCall {
    name: Produced<String>,
    binding: Option<Produced<FunctionBinding>>,
    output_name: Produced<String>,
    arguments: FunctionArguments,
    arguments_bound: bool,
    descriptions: RoutineCallDescriptions,
    alias: Option<Produced<String>>,
    column_aliases: Produced<Vec<String>>,
    ordinality: bool,
    column_types: Produced<Vec<String>>,
}

impl PreparedFunctionCall {
    pub(super) fn capture(
        call: &TableFunctionCall<'_>,
        arguments_bound: bool,
        control: &ProductionControl<'_>,
        prepare: impl FnMut(&ScalarExpr) -> Result<Produced<ScalarExpr>, SQLError>,
    ) -> Result<SharedFunctionCall, SQLError> {
        let prepared = Self {
            name: control.copy_text(call.name)?,
            binding: call
                .binding
                .map(|binding| binding.clone_with_control(control))
                .transpose()?,
            output_name: control.copy_text(call.output_name)?,
            arguments: prepare_function_arguments(call.args, control, prepare)?,
            arguments_bound,
            descriptions: RoutineCallDescriptions::default(),
            alias: call.alias.map(|name| control.copy_text(name)).transpose()?,
            column_aliases: crate::query::copy_names(call.column_aliases, control)?,
            ordinality: call.ordinality,
            column_types: crate::query::copy_names(call.column_types, control)?,
        };
        Ok(control
            .finish(prepared, control.empty_reservation())?
            .into_shared(control)?)
    }

    fn call(&self) -> TableFunctionCall<'_> {
        TableFunctionCall {
            name: &self.name,
            binding: self.binding.as_deref(),
            output_name: &self.output_name,
            relations: None,
            args: &self.arguments,
            function_states: self.arguments_bound.then(|| self.arguments.calls()),
            routine_descriptions: Some(&self.descriptions),
            alias: self.alias.as_deref().map(String::as_str),
            column_aliases: &self.column_aliases,
            ordinality: self.ordinality,
            column_types: &self.column_types,
        }
    }
}

/// Each stream owns only its current row and a shared immutable call. No argument or body is evaluated until the first pull, and an unfetched stream has no effects.
pub(super) fn deferred_function_rows<'a>(
    call: SharedFunctionCall,
    runtime: Arc<dyn SetFunctionRuntime + 'a>,
    params: &'a [SQLParam],
    outer_row: Option<crate::OwnedPhysicalRow>,
    width: usize,
) -> FunctionRows<'a> {
    crate::SQLRowStream::from_source(
        crate::query::table_functions::DeferredTableFunctionRows::new(move || {
            runtime
                .table_function_rows(call.call(), params, outer_row.as_ref())?
                .into_rows(width, &format!("table function `{}`", call.name.as_str()))
        }),
    )
}
