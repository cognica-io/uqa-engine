//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Domain diagnostics admit the selected catalog spelling and message destination.

use super::{AssignmentContext, SQLError};
use crate::error::DiagnosticObjects;
use uqa_core::memory::ProductionControl;

pub(super) fn violation(
    context: &dyn AssignmentContext,
    domain: &crate::catalog::domain::StoredDomain,
    constraint: Option<&str>,
    control: &ProductionControl<'_>,
) -> Result<SQLError, SQLError> {
    let name = context.domain_display_name_with_control(domain.oid, control)?;
    let message = if let Some(constraint) = constraint {
        control.format(format_args!(
            "value for domain {} violates check constraint \"{constraint}\"",
            name.as_str(),
        ))?
    } else {
        control.format(format_args!(
            "domain {} does not allow null values",
            name.as_str(),
        ))?
    };
    let header = control.reserve(size_of::<SQLError>() + size_of::<DiagnosticObjects>())?;
    let (schema, schema_memory) = control.copy_text(&domain.identity.schema)?.into_parts();
    let (name, name_memory) = control.copy_text(&domain.identity.name)?.into_parts();
    let state = if constraint.is_some() {
        "23514"
    } else {
        "23502"
    };
    let (constraint, check_memory) = match constraint {
        Some(constraint) => {
            let (value, memory) = control.copy_text(constraint)?.into_parts();
            (Some(value), memory)
        }
        None => (None, control.empty_reservation()),
    };
    let (text, memory) = message.into_parts();
    let memory = control.combine(
        memory,
        control.combine(
            header,
            control.combine(schema_memory, control.combine(name_memory, check_memory)),
        ),
    );
    let error = SQLError::admit_routine_message(state, control.finish(text, memory)?, control)?;
    Ok(error.with_objects(DiagnosticObjects {
        schema: Some(schema),
        data_type: Some(name),
        constraint,
        ..Default::default()
    }))
}
