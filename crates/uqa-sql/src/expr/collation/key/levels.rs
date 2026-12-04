//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    CollationElement, ComparisonLevels, DeclaredIcu, Key, SQLError, Strength,
    MERGE_SEPARATOR_PRIMARY,
};
use crate::expr::collation::{secondary_segment, CASE_MASK, TERTIARY_MASK};
use icu_collator::preferences::CollationCaseFirst;

const COMMON: u16 = 0x0500;

/// ICU compresses a sequence of common weights relative to the next noncommon weight.
#[derive(Clone, Copy)]
struct Compression {
    low: u8,
    middle: u8,
    high: u8,
    block: u8,
}

impl Compression {
    const fn symmetric(low: u8, block: u8) -> Self {
        Self {
            low,
            middle: low + (block - 1),
            high: low + 2 * (block - 1),
            block,
        }
    }

    fn flush(
        self,
        run: &mut usize,
        above: bool,
        mut emit: impl FnMut(u8) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let Some(mut left) = std::mem::take(run).checked_sub(1) else {
            return Ok(());
        };
        while left >= usize::from(self.block) {
            emit(self.middle)?;
            left -= usize::from(self.block);
        }
        let tail = left as u8;
        emit(if above {
            self.high - tail
        } else {
            self.low + tail
        })
    }
}

const SECONDARY: Compression = Compression::symmetric(5, 33);
const TERTIARY_ONLY: Compression = Compression::symmetric(5, 97);
const UPPER_TERTIARY: Compression = Compression::symmetric(0x85, 33);
const QUATERNARY: Compression = Compression::symmetric(0x1c, 113);
const LOWER_CASE: Compression = Compression::symmetric(1, 7);
const UPPER_CASE: Compression = Compression {
    low: 3,
    middle: 3,
    high: 15,
    block: 13,
};

impl Key<'_> {
    fn secondary_weights<'a>(
        &mut self,
        elements: impl Iterator<Item = &'a CollationElement>,
    ) -> Result<(), SQLError> {
        let mut run = 0;
        for element in elements {
            self.control.check()?;
            let weight = element.secondary();
            if weight == COMMON {
                run += 1;
            } else if weight != 0 {
                SECONDARY.flush(&mut run, weight > COMMON, |byte| self.byte(byte))?;
                self.significant(&weight.to_be_bytes())?;
            }
        }
        SECONDARY.flush(&mut run, false, |byte| self.byte(byte))
    }

    pub(super) fn secondary(
        &mut self,
        mut elements: &[CollationElement],
        backwards: bool,
    ) -> Result<(), SQLError> {
        if !backwards {
            return self.secondary_weights(elements.iter());
        }
        while !elements.is_empty() {
            let original = elements;
            let segment = secondary_segment(&mut elements, &self.control)?;
            self.secondary_weights(segment.iter().rev())?;
            if segment.len() < original.len() {
                self.byte(2)?;
            }
        }
        Ok(())
    }

    pub(super) fn case_level(
        &mut self,
        elements: &[CollationElement],
        levels: &ComparisonLevels<'_>,
    ) -> Result<(), SQLError> {
        let upper = levels.case_first == CollationCaseFirst::Upper;
        let range = if upper { UPPER_CASE } else { LOWER_CASE };
        let mut run = 0;
        let mut pending = None;
        let mut has_noncommon = false;
        let mut nibble = |value| {
            if let Some(first) = pending.take() {
                self.bytes.push_copy(first << 4 | value)?;
            } else {
                pending = Some(value);
            }
            Ok::<_, SQLError>(())
        };
        for element in elements {
            self.control.check()?;
            let Some(case) = element.case_weight(levels.strength == Strength::Primary) else {
                continue;
            };
            if case == 0 {
                run += 1;
            } else {
                range.flush(&mut run, !upper, &mut nibble)?;
                has_noncommon = true;
                let case = case as u8;
                nibble(if upper { 3 - case } else { 13 + case })?;
            }
        }
        if upper || has_noncommon {
            range.flush(&mut run, false, nibble)?;
        }
        if let Some(last) = pending {
            self.byte(last << 4)?;
        }
        Ok(())
    }

    pub(super) fn tertiary(
        &mut self,
        elements: &[CollationElement],
        levels: &ComparisonLevels<'_>,
    ) -> Result<(), SQLError> {
        let case = if levels.case_level {
            CollationCaseFirst::False
        } else {
            levels.case_first
        };
        let (mask, range) = match case {
            CollationCaseFirst::Upper => (CASE_MASK | TERTIARY_MASK, UPPER_TERTIARY),
            CollationCaseFirst::Lower => (CASE_MASK | TERTIARY_MASK, SECONDARY),
            _ => (TERTIARY_MASK, TERTIARY_ONLY),
        };
        let mut run = 0;
        for element in elements {
            self.control.check()?;
            let weight = element.non_primary().tertiary_case_quarternary(mask);
            if weight == 0 {
                continue;
            }
            if weight == COMMON {
                run += 1;
                continue;
            }
            let byte_weight = match case {
                CollationCaseFirst::Upper if element.secondary() != 0 => {
                    let inverted = weight ^ CASE_MASK;
                    if inverted < 0xc500 {
                        inverted - 0x4000
                    } else {
                        inverted
                    }
                }
                CollationCaseFirst::Upper => weight + 0x4000,
                CollationCaseFirst::Lower if weight > COMMON => weight + 0x4000,
                CollationCaseFirst::False if weight > COMMON => weight + 0xc000,
                _ => weight,
            };
            range.flush(&mut run, byte_weight >= u16::from(range.low) << 8, |byte| {
                self.byte(byte)
            })?;
            self.significant(&byte_weight.to_be_bytes())?;
        }
        range.flush(&mut run, false, |byte| self.byte(byte))
    }

    pub(super) fn quaternary(
        &mut self,
        elements: &[CollationElement],
        variable_limit: u32,
        locale: &DeclaredIcu,
    ) -> Result<(), SQLError> {
        let mut run = 0;
        let start = self.bytes.len();
        for element in elements {
            self.control.check()?;
            let primary = element.primary();
            if primary > MERGE_SEPARATOR_PRIMARY && primary < variable_limit {
                QUATERNARY.flush(&mut run, false, |byte| self.byte(byte))?;
                let bytes = locale.tables.primary(primary).to_be_bytes();
                if bytes[0] >= 0x1b {
                    self.byte(0x1b)?;
                }
                self.significant(&bytes)?;
                continue;
            }
            let lower = element.non_primary().bits();
            if lower == 0 {
                continue;
            }
            let quaternary = lower as u16;
            if quaternary & 0xc0 == 0 && quaternary > 0x0100 {
                run += 1;
            } else {
                QUATERNARY.flush(&mut run, true, |byte| self.byte(byte))?;
                self.byte(0xfc + ((quaternary >> 6) as u8 & 3))?;
            }
        }
        if variable_limit != 0 || self.bytes.len() != start {
            QUATERNARY.flush(&mut run, false, |byte| self.byte(byte))?;
        }
        Ok(())
    }
}
