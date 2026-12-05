//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve the schema and local name used for built-in function dispatch.

use super::{lowercase_function_name_with_control, FunctionName};
use uqa_core::{memory::ProductionControl, ValueRetentionError};

#[cfg(test)]
mod tests;

pub fn builtin_function_dispatch_name_with_control<'a>(
    name: &'a str,
    control: &ProductionControl<'_>,
) -> Result<FunctionName<'a>, ValueRetentionError> {
    let lower = lowercase_function_name_with_control(name, control)?;
    let offset = lower.len() - super::normalized_builtin_dispatch_name(&lower).len();
    match lower {
        FunctionName::Borrowed(name) => Ok(FunctionName::Borrowed(&name[offset..])),
        FunctionName::Owned(name) => {
            let (mut name, memory) = name.into_parts();
            name.drain(..offset);
            Ok(FunctionName::Owned(control.finish(name, memory)?))
        }
    }
}
