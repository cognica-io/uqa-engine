//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Persistent column binding for source schemas.

use crate::{RowSchema, SQLError};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

pub fn bound_source_schema(
    schema: &RowSchema,
    bound: Option<&[String]>,
) -> Result<RowSchema, SQLError> {
    bound_source_schema_with_control(
        schema,
        bound,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

pub fn bound_source_schema_with_control(
    schema: &RowSchema,
    bound: Option<&[String]>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    control.check()?;
    let Some(bound) = bound else {
        return Ok(schema.clone());
    };
    for name in bound {
        control.check()?;
        if !schema.columns().contains(name) {
            return Err(SQLError::UnknownColumn(
                control.copy_text(name)?.into_parts().0,
            ));
        }
    }
    RowSchema::select_with_control(
        schema,
        bound.iter().map(|name| (name.as_str(), name.as_str())),
        control,
    )
}

pub fn bound_source_column_names(
    current: Vec<String>,
    bound: Option<&[String]>,
) -> Result<Vec<String>, SQLError> {
    let Some(bound) = bound else {
        return Ok(current);
    };
    bound_source_column_names_with_control(
        current.iter().map(String::as_str),
        Some(bound),
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    .into_uncontrolled()
    .map_err(|_| unreachable!("ordinary source column selection"))
}

/// Select a stored declaration's bound columns before copying its public labels.
pub fn bound_source_column_names_with_control<'a>(
    current: impl IntoIterator<Item = &'a str>,
    bound: Option<&'a [String]>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<String>>, SQLError> {
    let mut output = ProductionVec::new(*control);
    visit_bound_source_columns_with_control(current, bound, control, &mut |name| {
        output.push_produced(control.copy_text(name)?)?;
        Ok(())
    })?;
    Ok(output.finish()?)
}

/// Validate stored names against the complete declaration before producing any selected output.
pub fn visit_bound_source_columns_with_control<'a>(
    current: impl IntoIterator<Item = &'a str>,
    bound: Option<&'a [String]>,
    control: &ProductionControl<'_>,
    visit: &mut impl FnMut(&'a str) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    control.check()?;
    let Some(bound) = bound else {
        for name in current {
            control.check()?;
            visit(name)?;
        }
        return Ok(());
    };
    let mut declared = uqa_core::memory::ProductionMap::new(*control);
    for name in current {
        declared.insert_copy(name, ())?;
    }
    for name in bound {
        control.check()?;
        if declared.get(name.as_str()).is_none() {
            return Err(SQLError::UnknownColumn(
                control.copy_text(name)?.into_parts().0,
            ));
        }
    }
    for name in bound {
        control.check()?;
        visit(name)?;
    }
    Ok(())
}

/// Lend the declared fields to a scan. An alias-only lookup retains the mapped prefix while checking every stored column.
pub fn bound_source_fields_with_control<'a, 'c>(
    current: impl IntoIterator<Item = &'a str>,
    bound: Option<&'a [String]>,
    prefix: Option<usize>,
    control: &ProductionControl<'c>,
) -> Result<ProductionVec<'c, &'a str>, SQLError> {
    let mut names = ProductionVec::new(*control);
    visit_bound_source_columns_with_control(current, bound, control, &mut |name| {
        if prefix.is_none_or(|limit| names.len() < limit) {
            names.push_copy(name)?;
        }
        Ok(())
    })?;
    Ok(names)
}

/// A range column alias names the corresponding ordinal of the bound source.
pub fn range_alias_field<'a>(
    field: &str,
    aliases: &[String],
    fields: &[&'a str],
) -> Option<&'a str> {
    aliases
        .iter()
        .zip(fields)
        .find_map(|(alias, physical)| (alias == field).then_some(*physical))
}
