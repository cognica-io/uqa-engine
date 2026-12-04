//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Deterministic built-in Unicode comparison owns decomposition and admitted scratch in SQL.

mod combining;
mod data;
mod elements;
mod mapping;
mod stream;
mod tables;

use crate::{
    catalog::collations::{builtin_collation_order, BuiltinCollationOrder},
    SQLError,
};
use elements::{
    CollationElement, CASE_MASK, CE_BUFFER_SIZE, NO_CE_PRIMARY, NO_CE_TERTIARY, TERTIARY_MASK,
};
use std::cmp::Ordering;
use stream::CollationElements;
use tables::{LocaleTables, SecondaryOrder};

const MERGE_SEPARATOR_PRIMARY: u32 = 0x0200_0000;
use uqa_core::{
    compare_bytes_with_control,
    memory::{ProductionControl, ProductionSmallVec},
};

/// Select the deterministic string-comparison provider. Callers preserve strict NULL handling before reaching this selection, as `PostgreSQL`'s `check_collation_set` does.
pub(in crate::expr) fn string_comparison_order(
    collation: u32,
) -> Result<BuiltinCollationOrder, SQLError> {
    if collation == 0 {
        return Err(crate::catalog::collations::indeterminate_error(
            "string comparison",
        ));
    }
    builtin_collation_order(collation)
        .ok_or_else(|| SQLError::Internal(format!("cache lookup failed for collation {collation}")))
}

/// Compare the deterministic `PostgreSQL` `unicode` built-in (root ICU, tertiary strength, normalization checking off). Byte-distinct strings retain distinct equality classes even when their Unicode weights match.
pub fn compare_unicode_with_control(
    left: &str,
    right: &str,
    control: &ProductionControl<'_>,
) -> Result<Ordering, SQLError> {
    compare_icu_with_control(left, right, "und", control)
}

pub(super) fn compare_icu_with_control(
    left: &str,
    right: &str,
    sort_locale: &str,
    control: &ProductionControl<'_>,
) -> Result<Ordering, SQLError> {
    let byte_order = compare_bytes_with_control(left.as_bytes(), right.as_bytes(), control)?;
    if byte_order.is_eq() {
        return Ok(byte_order);
    }
    let locale = LocaleTables::get(sort_locale)?;
    let elements = locale.elements()?;
    let mut left = CollationElements::new(left.chars(), *control, elements);
    let mut right = CollationElements::new(right.chars(), *control, elements);
    left.init()?;
    right.init()?;
    let mut left_ces = ProductionSmallVec::<[CollationElement; CE_BUFFER_SIZE]>::new(*control);
    let mut right_ces = ProductionSmallVec::<[CollationElement; CE_BUFFER_SIZE]>::new(*control);
    loop {
        let left_primary = next_primary(&mut left, &mut left_ces, locale.variable_limit)?;
        let right_primary = next_primary(&mut right, &mut right_ces, locale.variable_limit)?;
        if left_primary != right_primary {
            return Ok(locale
                .primary(left_primary)
                .cmp(&locale.primary(right_primary)));
        }
        if left_primary == NO_CE_PRIMARY {
            break;
        }
    }
    let secondary = if locale.secondary == SecondaryOrder::Backward {
        compare_backward_accents(&left_ces, &right_ces, control)?
    } else {
        compare_weights(
            left_ces.iter(),
            right_ces.iter(),
            CollationElement::secondary,
            control,
        )?
    };
    if !secondary.is_eq() {
        return Ok(secondary);
    }
    let order = compare_weights(
        left_ces.iter(),
        right_ces.iter(),
        |ce| tertiary(ce, locale.upper_first),
        control,
    )?;
    control.check()?;
    Ok(order.then(byte_order))
}

fn next_primary<'control>(
    elements: &mut CollationElements<'_, 'control, impl Iterator<Item = char>>,
    buffer: &mut ProductionSmallVec<'control, [CollationElement; CE_BUFFER_SIZE]>,
    variable_limit: u32,
) -> Result<u32, SQLError> {
    let mut shifted = false;
    loop {
        let element = elements.next()?;
        let primary = element.primary();
        if primary > MERGE_SEPARATOR_PRIMARY && primary < variable_limit {
            shifted = true;
            continue;
        }
        if shifted && primary == 0 {
            continue;
        }
        buffer.push(element)?;
        if primary != 0 {
            return Ok(primary);
        }
    }
}

fn compare_backward_accents(
    mut left: &[CollationElement],
    mut right: &[CollationElement],
    control: &ProductionControl<'_>,
) -> Result<Ordering, SQLError> {
    while !left.is_empty() || !right.is_empty() {
        let l = secondary_segment(&mut left, control)?;
        let r = secondary_segment(&mut right, control)?;
        let order = compare_weights(
            l.iter().rev(),
            r.iter().rev(),
            CollationElement::secondary,
            control,
        )?;
        if !order.is_eq() {
            return Ok(order);
        }
    }
    Ok(Ordering::Equal)
}

// Canadian French reverses accents within each U+FFFE-delimited segment.
fn secondary_segment<'a>(
    remaining: &mut &'a [CollationElement],
    control: &ProductionControl<'_>,
) -> Result<&'a [CollationElement], SQLError> {
    for (i, ce) in remaining.iter().enumerate() {
        control.check()?;
        if (NO_CE_PRIMARY..=MERGE_SEPARATOR_PRIMARY).contains(&ce.primary()) {
            let (segment, rest) = remaining.split_at(i);
            *remaining = &rest[1..];
            return Ok(segment);
        }
    }
    Ok(std::mem::take(remaining))
}

fn compare_weights<'a>(
    mut left: impl Iterator<Item = &'a CollationElement>,
    mut right: impl Iterator<Item = &'a CollationElement>,
    weight: impl Fn(CollationElement) -> u16,
    control: &ProductionControl<'_>,
) -> Result<Ordering, SQLError> {
    let next_weight =
        |iter: &mut dyn Iterator<Item = &'a CollationElement>| -> Result<Option<u16>, SQLError> {
            for element in iter {
                control.check()?;
                let value = weight(*element);
                if value != 0 {
                    return Ok(Some(value));
                }
            }
            Ok(None)
        };
    loop {
        let l = next_weight(&mut left)?;
        let r = next_weight(&mut right)?;
        let order = l.cmp(&r);
        if !order.is_eq() || l.is_none() {
            return Ok(order);
        }
    }
}

fn tertiary(ce: CollationElement, upper_first: bool) -> u16 {
    let mask = if upper_first {
        CASE_MASK | TERTIARY_MASK
    } else {
        TERTIARY_MASK
    };
    let value = ce.non_primary().tertiary_case_quarternary(mask);
    if upper_first && value > NO_CE_TERTIARY {
        if ce.secondary() == 0 {
            value + 0x4000
        } else {
            value ^ CASE_MASK
        }
    } else {
        value
    }
}

#[cfg(test)]
mod tests;
