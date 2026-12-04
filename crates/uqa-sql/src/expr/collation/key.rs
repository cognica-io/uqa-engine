//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! ICU 76.1 sort keys, including the terminating zero used by `PostgreSQL`'s text hash functions.

use super::{
    elements::CollationElement, identical, next_primary, stream::CollationElements,
    tables::ComparisonLevels, DeclaredIcu, ProductionControl, ProductionSmallVec, SQLError,
    Strength, CE_BUFFER_SIZE, MERGE_SEPARATOR_PRIMARY, NO_CE_PRIMARY,
};
use uqa_core::memory::{Produced, ProductionVec};

mod bocsu;
mod levels;
#[cfg(test)]
mod tests;

impl DeclaredIcu {
    pub(crate) fn sort_key(
        &self,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<u8>>, SQLError> {
        let levels = self.tables.levels(Some(&self.settings))?;
        let mut input = CollationElements::new(text.chars(), *control, levels.elements);
        input.init()?;
        let mut key = Key::new(*control);
        let mut previous = 0;
        let mut retained = ProductionSmallVec::<[CollationElement; CE_BUFFER_SIZE]>::new(*control);
        let need_lower = levels.strength >= Strength::Secondary || levels.case_level;
        loop {
            let weight = next_primary(
                &mut input,
                |ce| {
                    if need_lower {
                        retained.push(ce)?;
                    }
                    Ok(())
                },
                levels.variable_limit,
                levels.strength >= Strength::Quaternary,
            )?;
            if weight == NO_CE_PRIMARY {
                break;
            }
            key.primary(weight, self.tables.primary(weight), &mut previous)?;
        }
        if need_lower {
            // The end-of-input element terminates compression and has no weight of its own.
            let (_, elements) = retained.split_last().expect("end of collation input");
            key.lower_levels(elements, &levels, self)?;
        }
        if levels.strength == Strength::Identical {
            key.byte(1)?;
            bocsu::write(&mut key, &identical::nfd(text, control)?)?;
        }
        key.byte(0)?;
        Ok(key.bytes.finish()?)
    }
}

struct Key<'a> {
    bytes: ProductionVec<'a, u8>,
    control: ProductionControl<'a>,
}

impl<'a> Key<'a> {
    fn new(control: ProductionControl<'a>) -> Self {
        Self {
            bytes: ProductionVec::new(control),
            control,
        }
    }

    fn byte(&mut self, byte: u8) -> Result<(), SQLError> {
        Ok(self.bytes.push_copy(byte)?)
    }

    fn primary(
        &mut self,
        original: u32,
        reordered: u32,
        previous: &mut u32,
    ) -> Result<(), SQLError> {
        // The ICU 76.1 root data marks these lead bytes compressible before script reordering.
        let compressible = matches!(original.to_be_bytes()[0], 0x61..=0x80 | 0xfe);
        let [lead, rest @ ..] = reordered.to_be_bytes();
        if !compressible || lead != previous.to_be_bytes()[0] {
            if *previous != 0 {
                if reordered >= *previous {
                    self.byte(0xff)?;
                } else if lead > 2 {
                    self.byte(3)?;
                }
            }
            self.byte(lead)?;
            *previous = if compressible { reordered } else { 0 };
        }
        self.significant(&rest)
    }

    fn significant(&mut self, bytes: &[u8]) -> Result<(), SQLError> {
        let count = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        Ok(self.bytes.extend_from_slice(&bytes[..count])?)
    }

    fn lower_levels(
        &mut self,
        elements: &[CollationElement],
        levels: &ComparisonLevels<'_>,
        locale: &DeclaredIcu,
    ) -> Result<(), SQLError> {
        if levels.strength >= Strength::Secondary {
            self.byte(1)?;
            self.secondary(elements, levels.backwards)?;
        }
        if levels.case_level {
            self.byte(1)?;
            self.case_level(elements, levels)?;
        }
        if levels.strength >= Strength::Tertiary {
            self.byte(1)?;
            self.tertiary(elements, levels)?;
        }
        if levels.strength >= Strength::Quaternary {
            self.byte(1)?;
            self.quaternary(elements, levels.variable_limit, locale)?;
        }
        Ok(())
    }
}
