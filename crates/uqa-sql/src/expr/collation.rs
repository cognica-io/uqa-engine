//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Deterministic built-in Unicode comparison owns decomposition and admitted scratch in SQL.

mod combining;
mod data;
mod elements;
mod identical;
mod mapping;
mod numeric;
mod stream;
mod tables;

use crate::catalog::collations::{declared_ordering, IcuOrdering};
use crate::{
    catalog::collations::{builtin_collation_order, BuiltinCollationOrder},
    SQLError,
};
use elements::{
    CollationElement, CASE_MASK, CE_BUFFER_SIZE, NO_CE_PRIMARY, NO_CE_TERTIARY, TERTIARY_MASK,
};
use icu_collator::{
    options::{MaxVariable, Strength},
    preferences::CollationCaseFirst,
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
    compare_levels(
        left,
        right,
        LocaleTables::get(sort_locale)?,
        None,
        true,
        control,
    )
}

pub(crate) struct DeclaredIcu {
    tables: &'static LocaleTables,
    settings: IcuOrdering,
    deterministic: bool,
}

impl DeclaredIcu {
    pub(crate) fn open(
        locale: &str,
        rules: Option<&str>,
        deterministic: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        control.check()?;
        let mut settings = declared_ordering(locale)?;
        if let Some(rules) = rules {
            settings.apply_rules(locale, rules, control)?;
        }
        Ok(Self {
            tables: LocaleTables::get(settings.data_locale)?,
            settings,
            deterministic,
        })
    }

    pub(crate) fn compare(
        &self,
        left: &str,
        right: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Ordering, SQLError> {
        compare_levels(
            left,
            right,
            self.tables,
            Some(&self.settings),
            self.deterministic,
            control,
        )
    }
}

fn compare_levels(
    left_text: &str,
    right_text: &str,
    locale: &LocaleTables,
    options: Option<&IcuOrdering>,
    deterministic: bool,
    control: &ProductionControl<'_>,
) -> Result<Ordering, SQLError> {
    let (left, right) = (left_text, right_text);
    let byte_order = compare_bytes_with_control(left.as_bytes(), right.as_bytes(), control)?;
    if byte_order.is_eq() {
        return Ok(byte_order);
    }
    let tie = if deterministic {
        byte_order
    } else {
        Ordering::Equal
    };
    let strength = options
        .and_then(|o| o.strength)
        .unwrap_or(Strength::Tertiary);
    let case_level = options.and_then(|o| o.case_level).unwrap_or(false);
    let case_first = options
        .and_then(|o| o.case_first)
        .unwrap_or(if locale.upper_first {
            CollationCaseFirst::Upper
        } else {
            CollationCaseFirst::False
        });
    let upper_first = case_first == CollationCaseFirst::Upper;
    let backwards = options
        .and_then(|o| o.backwards)
        .unwrap_or(locale.secondary == SecondaryOrder::Backward);
    let variable_limit = match options.and_then(|o| o.alternate_shifted) {
        Some(false) => 0,
        shifted if shifted == Some(true) || locale.variable_limit != 0 => locale
            .variable_limit_for(
                options
                    .and_then(|o| o.max_variable)
                    .unwrap_or(MaxVariable::Punctuation),
            )?,
        _ => 0,
    };
    let mut elements = locale.elements()?;
    if let Some(normalize) = options.and_then(|o| o.normalization) {
        elements.normalize = normalize;
    }
    if options.and_then(|o| o.numeric) == Some(true) {
        elements.numeric_primary = Some(locale.numeric_primary()?);
    }
    let mut left = CollationElements::new(left.chars(), *control, elements);
    let mut right = CollationElements::new(right.chars(), *control, elements);
    left.init()?;
    right.init()?;
    let mut left_ces = ProductionSmallVec::<[CollationElement; CE_BUFFER_SIZE]>::new(*control);
    let mut right_ces = ProductionSmallVec::<[CollationElement; CE_BUFFER_SIZE]>::new(*control);
    loop {
        let left_primary = next_primary(
            &mut left,
            &mut left_ces,
            variable_limit,
            strength >= Strength::Quaternary,
        )?;
        let right_primary = next_primary(
            &mut right,
            &mut right_ces,
            variable_limit,
            strength >= Strength::Quaternary,
        )?;
        if left_primary != right_primary {
            return Ok(locale
                .primary(left_primary)
                .cmp(&locale.primary(right_primary)));
        }
        if left_primary == NO_CE_PRIMARY {
            break;
        }
    }
    let secondary = if strength < Strength::Secondary {
        Ordering::Equal
    } else if backwards {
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
    if case_level {
        let order = compare_weights(
            left_ces.iter(),
            right_ces.iter(),
            |ce| {
                ce.case_weight(strength == Strength::Primary)
                    .map_or(0, |bits| if upper_first { 4 - bits } else { 1 + bits })
            },
            control,
        )?;
        if !order.is_eq() {
            return Ok(order);
        }
    }
    if strength < Strength::Tertiary {
        return Ok(tie);
    }
    let include_case = !case_level && case_first != CollationCaseFirst::False;
    let order = compare_weights(
        left_ces.iter(),
        right_ces.iter(),
        |ce| tertiary(ce, include_case, upper_first),
        control,
    )?;
    control.check()?;
    if !order.is_eq() {
        return Ok(order);
    }
    if strength >= Strength::Quaternary {
        let order = compare_weights(
            left_ces.iter(),
            right_ces.iter(),
            |ce| locale.primary(ce.quaternary_weight()),
            control,
        )?;
        if !order.is_eq() {
            return Ok(order);
        }
    }
    if strength == Strength::Identical {
        return Ok(identical::compare(left_text, right_text, control)?.then(tie));
    }
    Ok(tie)
}

fn next_primary<'control>(
    elements: &mut CollationElements<'_, 'control, impl Iterator<Item = char>>,
    buffer: &mut ProductionSmallVec<'control, [CollationElement; CE_BUFFER_SIZE]>,
    variable_limit: u32,
    retain_shifted: bool,
) -> Result<u32, SQLError> {
    let mut shifted = false;
    loop {
        let element = elements.next()?;
        let primary = element.primary();
        if primary > MERGE_SEPARATOR_PRIMARY && primary < variable_limit {
            shifted = true;
            if retain_shifted {
                buffer.push(element.shifted())?;
            }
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

fn compare_weights<'a, W: Copy + Ord + Default>(
    mut left: impl Iterator<Item = &'a CollationElement>,
    mut right: impl Iterator<Item = &'a CollationElement>,
    weight: impl Fn(CollationElement) -> W,
    control: &ProductionControl<'_>,
) -> Result<Ordering, SQLError> {
    let next_weight =
        |iter: &mut dyn Iterator<Item = &'a CollationElement>| -> Result<Option<W>, SQLError> {
            for element in iter {
                control.check()?;
                let value = weight(*element);
                if value != W::default() {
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

fn tertiary(ce: CollationElement, include_case: bool, upper_first: bool) -> u16 {
    let mask = if include_case {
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
