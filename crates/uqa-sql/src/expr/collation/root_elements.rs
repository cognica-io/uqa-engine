//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Look up the neighboring weights in ICU's compact root collation element table.

use super::{elements::CollationElement, tables::primary_is_compressible};
use zerovec::ZeroSlice;

const SECONDARY_TERTIARY: u32 = 0x80;
const PRIMARY_MASK: u32 = 0xffff_ff00;
const STEP_MASK: u32 = 0x7f;

pub(super) struct RootElements(&'static ZeroSlice<u32>);

impl RootElements {
    pub fn get() -> Self {
        Self(
            ZeroSlice::parse_bytes(include_bytes!("icu76-root-elements.bin"))
                .expect("validated ICU root elements"),
        )
    }

    fn word(&self, index: usize) -> u32 {
        self.0.get(index).expect("validated ICU root element index")
    }

    fn tertiary_start(&self) -> usize {
        self.word(0) as usize
    }
    fn secondary_start(&self) -> usize {
        self.word(1) as usize
    }
    fn primary_start(&self) -> usize {
        self.word(2) as usize
    }
    pub fn common(&self) -> u32 {
        self.word(3)
    }
    pub fn last_common_secondary(&self) -> u32 {
        (self.word(4) >> 16) & 0xff00
    }
    pub fn secondary_boundary(&self) -> u32 {
        (self.word(4) >> 8) & 0xff00
    }
    pub fn tertiary_boundary(&self) -> u32 {
        (self.word(4) << 8) & 0xff00
    }
    pub fn first_primary(&self) -> u32 {
        self.word(self.primary_start())
    }

    pub fn ignorable(&self, secondary: bool, first: bool) -> CollationElement {
        let (start, limit) = if secondary {
            (self.secondary_start(), self.primary_start())
        } else {
            (self.tertiary_start(), self.secondary_start())
        };
        CollationElement::new(u64::from(
            self.word(if first { start } else { limit - 1 }) & !SECONDARY_TERTIARY,
        ))
    }

    /// Greatest primary entry no greater than the query. Interleaved secondary/tertiary entries belong to the preceding primary.
    fn primary_index(&self, primary: u32) -> Option<usize> {
        let mut low = self.primary_start();
        let mut high = self.0.len() - 1;
        if primary < self.word(low) || primary >= self.word(high) {
            return None;
        }
        while high - low > 1 {
            let mid = low + (high - low) / 2;
            let mut index = mid;
            while index < high && self.word(index) & SECONDARY_TERTIARY != 0 {
                index += 1;
            }
            if index == high {
                index = mid;
                while index > low && self.word(index) & SECONDARY_TERTIARY != 0 {
                    index -= 1;
                }
                if index == low {
                    break;
                }
            }
            if self.word(index) & PRIMARY_MASK > primary {
                high = index;
            } else {
                low = index;
            }
        }
        Some(low)
    }

    pub fn primary_after(&self, primary: u32) -> Option<u32> {
        let index = self.primary_index(primary)?;
        let next = self.word(index + 1);
        if next & SECONDARY_TERTIARY == 0 && next & STEP_MASK != 0 {
            return Some(super::data::offset_primary(
                primary,
                (next & STEP_MASK) as i32,
                primary_is_compressible(primary),
                primary & 0xffff != 0,
            ));
        }
        (index + 1..self.0.len())
            .map(|i| self.word(i))
            .find(|w| w & SECONDARY_TERTIARY == 0)
            .map(|w| w & PRIMARY_MASK)
    }

    pub fn first_at_least(&self, boundary: u32) -> Option<u32> {
        let index = self.primary_index(boundary)?;
        let at = self.word(index) & PRIMARY_MASK;
        if at == boundary {
            Some(at)
        } else {
            self.primary_after(at)
        }
    }

    pub fn primary_before(&self, primary: u32) -> Option<u32> {
        let index = self.primary_index(primary)?;
        let at = self.word(index);
        let step = if primary == at & PRIMARY_MASK {
            let step = at & STEP_MASK;
            if step == 0 {
                return (self.primary_start()..index)
                    .rev()
                    .map(|i| self.word(i))
                    .find(|w| w & SECONDARY_TERTIARY == 0)
                    .map(|w| w & PRIMARY_MASK);
            }
            step
        } else {
            let next = self.word(index + 1);
            if next & SECONDARY_TERTIARY != 0 || next & STEP_MASK == 0 {
                return Some(at & PRIMARY_MASK);
            }
            next & STEP_MASK
        };
        Some(super::data::offset_primary(
            primary,
            -(step as i32),
            primary_is_compressible(primary),
            primary & 0xffff != 0,
        ))
    }

    /// The explicit secondary/tertiary deltas plus the implicit common pair of a nonzero primary.
    fn lower_pairs(&self, primary: u32) -> impl Iterator<Item = (u32, u32)> + '_ {
        let start = if primary == 0 {
            self.tertiary_start()
        } else {
            self.primary_index(primary).map_or(self.0.len(), |i| i + 1)
        };
        (primary != 0)
            .then(|| self.common())
            .into_iter()
            .chain(
                (start..self.0.len())
                    .map(|i| self.word(i))
                    .take_while(|w| w & SECONDARY_TERTIARY != 0)
                    .map(|w| w & !SECONDARY_TERTIARY),
            )
            .map(|w| (w >> 16, w & 0xffff))
    }

    pub fn adjacent_secondary(&self, primary: u32, secondary: u32, before: bool) -> u32 {
        let weights = self.lower_pairs(primary).map(|(s, _)| s);
        if before {
            weights
                .filter(|&w| w < secondary)
                .max()
                .unwrap_or(if primary == 0 { 0 } else { 0x0100 })
        } else {
            weights.filter(|&w| w > secondary).min().unwrap_or_else(|| {
                if primary == 0 {
                    0x1_0000
                } else {
                    self.secondary_boundary()
                }
            })
        }
    }

    pub fn adjacent_tertiary(
        &self,
        primary: u32,
        secondary: u32,
        tertiary: u32,
        before: bool,
    ) -> u32 {
        let weights = self
            .lower_pairs(primary)
            .filter_map(|(s, t)| (s == secondary).then_some(t));
        if before {
            weights
                .filter(|&w| w < tertiary)
                .max()
                .unwrap_or(if primary == 0 && secondary == 0 {
                    0
                } else {
                    0x0100
                })
        } else {
            weights.filter(|&w| w > tertiary).min().unwrap_or_else(|| {
                if primary == 0 && secondary == 0 {
                    0x4000
                } else {
                    self.tertiary_boundary()
                }
            })
        }
    }
}
