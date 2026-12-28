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
mod key;
mod mapping;
mod normalization;
mod numeric;
pub(super) use normalization::{nfkc_fragments, unicode_call};
mod profiles;
mod root_elements;
mod stream;
mod tables;
mod tailoring;
mod tailoring_weights;
mod weight_allocation;

pub(crate) use identical::nfc_boundary_before;

use crate::catalog::collations::{declared_ordering, ICUOrdering};
use crate::{
    catalog::collations::{builtin_collation_order, BuiltinCollationOrder},
    SQLError,
};
use elements::{
    CollationElement, CASE_MASK, CE_BUFFER_SIZE, NO_CE_PRIMARY, NO_CE_TERTIARY, TERTIARY_MASK,
};
use icu_collator::{options::Strength, preferences::CollationCaseFirst};
use std::cmp::Ordering;
use stream::CollationElements;
use tables::LocaleTables;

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
        .ok_or_else(|| crate::catalog::collations::missing_error(collation))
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

pub(crate) struct DeclaredICU {
    tables: &'static LocaleTables,
    settings: ICUOrdering,
    deterministic: bool,
    tailoring: Option<tailoring::Tailoring>,
}

impl DeclaredICU {
    pub(crate) fn open(
        locale: &str,
        rules: Option<&str>,
        deterministic: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        control.check()?;
        let mut settings = declared_ordering(locale, control)?;
        let tailoring = if let Some(rules) = rules {
            tailoring::Builder::compile(&mut settings, locale, rules, *control)?
        } else {
            None
        };
        Ok(Self {
            tables: LocaleTables::get(settings.data_locale)?,
            settings,
            deterministic,
            tailoring,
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
            Some(self),
            self.deterministic,
            control,
        )
    }
}

fn compare_levels(
    left_text: &str,
    right_text: &str,
    locale: &LocaleTables,
    declared: Option<&DeclaredICU>,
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
    let levels = locale.levels(declared.map(|icu| &icu.settings))?;
    let upper_first = levels.case_first == CollationCaseFirst::Upper;
    let tailoring = declared.and_then(|icu| icu.tailoring.as_ref());
    let mut left = CollationElements::for_text(left, *control, levels.elements, tailoring)?;
    let mut right = CollationElements::for_text(right, *control, levels.elements, tailoring)?;
    let mut left_ces = ProductionSmallVec::<[CollationElement; CE_BUFFER_SIZE]>::new(*control);
    let mut right_ces = ProductionSmallVec::<[CollationElement; CE_BUFFER_SIZE]>::new(*control);
    loop {
        let left_primary = next_primary(
            &mut left,
            |ce| left_ces.push(ce),
            levels.variable_limit,
            levels.strength >= Strength::Quaternary,
        )?;
        let right_primary = next_primary(
            &mut right,
            |ce| right_ces.push(ce),
            levels.variable_limit,
            levels.strength >= Strength::Quaternary,
        )?;
        if left_primary != right_primary {
            return Ok(levels
                .primary(left_primary)
                .cmp(&levels.primary(right_primary)));
        }
        if left_primary == NO_CE_PRIMARY {
            break;
        }
    }
    let secondary = if levels.strength < Strength::Secondary {
        Ordering::Equal
    } else if levels.backwards {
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
    if levels.case_level {
        let order = compare_weights(
            left_ces.iter(),
            right_ces.iter(),
            |ce| {
                ce.case_weight(levels.strength == Strength::Primary)
                    .map_or(0, |bits| if upper_first { 4 - bits } else { 1 + bits })
            },
            control,
        )?;
        if !order.is_eq() {
            return Ok(order);
        }
    }
    if levels.strength < Strength::Tertiary {
        return Ok(tie);
    }
    let include_case = !levels.case_level && levels.case_first != CollationCaseFirst::False;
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
    if levels.strength >= Strength::Quaternary {
        let order = compare_weights(
            left_ces.iter(),
            right_ces.iter(),
            |ce| levels.primary(ce.quaternary_weight()),
            control,
        )?;
        if !order.is_eq() {
            return Ok(order);
        }
    }
    if levels.strength == Strength::Identical {
        return Ok(identical::compare(left_text, right_text, control)?.then(tie));
    }
    Ok(tie)
}

fn next_primary(
    elements: &mut CollationElements<'_, '_, impl Iterator<Item = char>>,
    mut retain: impl FnMut(CollationElement) -> Result<(), uqa_core::ValueRetentionError>,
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
                retain(element.shifted())?;
            }
            continue;
        }
        if shifted && primary == 0 {
            continue;
        }
        retain(element)?;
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
