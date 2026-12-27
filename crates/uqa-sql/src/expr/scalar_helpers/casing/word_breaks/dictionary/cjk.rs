//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Weighted word selection in ICU 76's `CjkBreakEngine`. Minimize the sum of dictionary costs on the NFKC input and report each selected break in the original UTF-8 string.

use super::super::BATCH;
use super::{Dictionary, Trie};
use icu_collections::char16trie::TrieResult;
use icu_normalizer::{properties::CanonicalComposition, ComposingNormalizer};
use uqa_core::{
    memory::{ProductionControl, ProductionVec},
    ValueRetentionError,
};

// ICU 76 dictbe.cpp uses UTF-16 units for dictionary search and scalars for a Katakana group.
const MAX_WORD_UNITS: usize = 20;
const MAX_KATAKANA_GROUP: usize = 20;
const UNKNOWN_COST: u64 = u8::MAX as u64;
const KATAKANA_COST: [u64; 8] = [984, 408, 240, 204, 252, 300, 372, 480];
const LONG_KATAKANA_COST: u64 = 8192;

fn katakana(c: char) -> bool {
    matches!(c, '\u{30a1}'..='\u{30fa}' | '\u{30fc}'..='\u{30fe}' | '\u{ff66}'..='\u{ff9f}')
}

#[derive(Clone, Copy)]
struct Prefix {
    cost: u64,
    previous: usize,
}

impl Prefix {
    fn offer(&mut self, cost: u64, previous: usize) {
        if cost < self.cost {
            *self = Self { cost, previous };
        }
    }
}

#[derive(Clone, Copy)]
struct Unit {
    scalar: char,
    offset: usize,
    /// Best path to the boundary following this scalar.
    prefix: Prefix,
}

fn normalized<'a>(
    text: &str,
    control: &ProductionControl<'a>,
) -> Result<ProductionVec<'a, Unit>, ValueRetentionError> {
    let normalizer = ComposingNormalizer::new_nfkc();
    let mut units: ProductionVec<'_, Unit> = ProductionVec::new(*control);
    let mut start = 0;
    for (offset, original) in text.char_indices() {
        // Within the CJK engine's set, only halfwidth voicing marks can continue a normalization fragment. Keep the fragment's source offset even for an uncomposed mark.
        let continues = matches!(original, '\u{ff9e}' | '\u{ff9f}');
        if !continues {
            start = offset;
        }
        for scalar in normalizer.normalize_iter(std::iter::once(original)) {
            if continues {
                if let Some(last) = units.as_mut_slice().last_mut() {
                    if let Some(composed) = CanonicalComposition::new().compose(last.scalar, scalar)
                    {
                        last.scalar = composed;
                        continue;
                    }
                }
            }
            units.push_copy(Unit {
                scalar,
                offset: start,
                prefix: Prefix {
                    cost: u64::MAX,
                    previous: 0,
                },
            })?;
        }
    }
    Ok(units)
}

fn select(
    units: &mut [Unit],
    trie: Trie,
    control: &ProductionControl<'_>,
) -> Result<(), ValueRetentionError> {
    let mut in_katakana = false;
    let mut cost = 0;
    for index in 0..units.len() {
        if index.is_multiple_of(BATCH) {
            control.check()?;
        }
        let run = &mut units[index..];
        let mut cursor = trie.cursor();
        let mut single = false;
        let mut length = 0;
        for (i, unit) in run.iter_mut().enumerate() {
            length += unit.scalar.len_utf16();
            match cursor.next(unit.scalar) {
                TrieResult::NoMatch => break,
                TrieResult::NoValue => {}
                result @ (TrieResult::Intermediate(value) | TrieResult::FinalValue(value)) => {
                    single |= i == 0;
                    unit.prefix.offer(
                        cost + u64::try_from(value).expect("unsigned CJK word cost"),
                        index,
                    );
                    if matches!(result, TrieResult::FinalValue(_)) {
                        break;
                    }
                }
            }
            if length >= MAX_WORD_UNITS {
                break;
            }
        }
        if !single {
            run[0].prefix.offer(cost + UNKNOWN_COST, index);
        }
        let current = katakana(run[0].scalar);
        if current && !in_katakana {
            let count = run
                .iter()
                .take(MAX_KATAKANA_GROUP)
                .take_while(|unit| katakana(unit.scalar))
                .count();
            if count < MAX_KATAKANA_GROUP {
                let group = KATAKANA_COST
                    .get(count - 1)
                    .copied()
                    .unwrap_or(LONG_KATAKANA_COST);
                run[count - 1].prefix.offer(cost + group, index);
            }
        }
        in_katakana = current;
        cost = run[0].prefix.cost;
    }
    Ok(())
}

pub(super) fn subdivide(
    text: &str,
    base: usize,
    offsets: &mut ProductionVec<'_, usize>,
    control: &ProductionControl<'_>,
) -> Result<(), ValueRetentionError> {
    let mut units = normalized(text, control)?;
    select(units.as_mut_slice(), Dictionary::CJK.data(), control)?;
    let before = offsets.len();
    let mut end = units.len();
    let mut last = text.len();
    while end > 0 {
        let start = units[end - 1].prefix.previous;
        let offset = units[start].offset;
        if offset > 0 && offset != last {
            offsets.push_copy(base + offset)?;
            last = offset;
        }
        end = start;
    }
    offsets.as_mut_slice()[before..].reverse();
    Ok(())
}
