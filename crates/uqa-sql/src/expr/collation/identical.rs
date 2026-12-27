//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The identical ICU level compares canonical decompositions, with U+FFFE below every other scalar.

use super::{combining::order_combining, Ordering, ProductionControl, SQLError};
use icu_normalizer::{properties::CanonicalCombiningClassMap, DecomposingNormalizer};
use icu_properties::props::CanonicalCombiningClass;
use uqa_core::{
    memory::{Produced, ProductionVec},
    ValueRetentionError,
};

/// A leading decomposed starter forms an NFC boundary unless it composes backwards.
pub(crate) fn nfc_boundary_before(scalar: char) -> bool {
    composition_boundary_before(scalar, &DecomposingNormalizer::new_nfd())
}

pub(super) fn composition_boundary_before(
    scalar: char,
    normalizer: &icu_normalizer::DecomposingNormalizerBorrowed<'_>,
) -> bool {
    let first = normalizer
        .normalize_iter(std::iter::once(scalar))
        .next()
        .expect("nonempty decomposition");
    let data = icu_normalizer::provider::Baked::SINGLETON_NORMALIZER_NFD_DATA_V1;
    CanonicalCombiningClassMap::new().get_u8(first) == 0
        && data.trie.get(first) & super::elements::BACKWARD_COMBINING_MARKER == 0
}

pub(super) fn nfd(
    text: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<char>>, SQLError> {
    decompose(text, true, control)
}

pub(super) fn decompose(
    text: &str,
    reorder: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<char>>, SQLError> {
    Ok(ordered_decomposition(
        text,
        DecomposingNormalizer::new_nfd(),
        reorder,
        control,
    )?)
}

pub(super) fn ordered_decomposition(
    text: &str,
    normalizer: icu_normalizer::DecomposingNormalizerBorrowed<'_>,
    reorder: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<char>>, ValueRetentionError> {
    let classes = CanonicalCombiningClassMap::new();
    let class = |c: char| CanonicalCombiningClass::from_icu4c_value(classes.get_u8(c));
    let mut result = ProductionVec::new(*control);
    let mut marks = 0;
    for scalar in text.chars() {
        for c in normalizer.normalize_iter(std::iter::once(scalar)) {
            if reorder && class(c) == CanonicalCombiningClass::NotReordered {
                order_combining(&mut result.as_mut_slice()[marks..], class, *control)?;
                marks = result.len() + 1;
            }
            result.push_copy(c)?;
        }
    }
    if reorder {
        order_combining(&mut result.as_mut_slice()[marks..], class, *control)?;
    }
    result.finish()
}

pub(super) fn compare(
    left: &str,
    right: &str,
    control: &ProductionControl<'_>,
) -> Result<Ordering, SQLError> {
    let left = nfd(left, control)?;
    let right = nfd(right, control)?;
    for (&l, &r) in left.iter().zip(right.iter()) {
        control.check()?;
        let weight = |c| (c != '\u{fffe}', c);
        let order = weight(l).cmp(&weight(r));
        if !order.is_eq() {
            return Ok(order);
        }
    }
    Ok(left.len().cmp(&right.len()))
}
