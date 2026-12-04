//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Allocate the ICU variable-length weights between adjacent collation elements.

use super::tables::primary_is_compressible;
use icu_collator::options::Strength;

#[derive(Clone, Copy, Default)]
struct Range {
    start: u32,
    end: u32,
    len: usize,
    count: u64,
}

pub(super) struct WeightAllocation {
    min: [u8; 4],
    max: [u8; 4],
    ranges: [Range; 7],
    count: usize,
    current: usize,
}

fn length(weight: u32) -> usize {
    4 - weight.trailing_zeros() as usize / 8
}

fn unit(len: usize) -> u32 {
    1 << ((4 - len) * 8)
}
fn truncate(weight: u32, len: usize) -> u32 {
    weight & !(unit(len) - 1)
}
fn byte(weight: u32, len: usize) -> u8 {
    weight.to_be_bytes()[len - 1]
}
fn with_trail(weight: u32, len: usize, trail: u8) -> u32 {
    let mut bytes = weight.to_be_bytes();
    bytes[len - 1] = trail;
    bytes[len..].fill(0);
    u32::from_be_bytes(bytes)
}

impl WeightAllocation {
    pub fn new(strength: Strength, lower: u32, upper: u32, needed: usize) -> Option<Self> {
        if needed == 0 || lower == 0 || lower >= upper {
            return None;
        }
        let (middle, min, max) = match strength {
            Strength::Primary => {
                let (low, high) = if primary_is_compressible(lower) {
                    (4, 254)
                } else {
                    (2, 255)
                };
                (1, [3, low, 2, 2], [255, high, 255, 255])
            }
            Strength::Secondary => (3, [0, 0, 2, 2], [0, 0, 255, 255]),
            Strength::Tertiary => (3, [0, 0, 2, 2], [0, 0, 63, 63]),
            _ => return None,
        };
        let mut result = Self {
            min,
            max,
            ranges: [Range::default(); 7],
            count: 0,
            current: 0,
        };
        result.between(lower, upper, middle)?;
        result.select(needed as u64)?;
        Some(result)
    }

    fn width(&self, len: usize) -> u64 {
        u64::from(self.max[len - 1]) - u64::from(self.min[len - 1]) + 1
    }

    fn advance(&self, weight: u32, len: usize, mut offset: u64) -> Option<u32> {
        let mut digits = weight.to_be_bytes();
        for i in (0..len).rev() {
            let value = u64::from(digits[i]) + offset;
            if value <= u64::from(self.max[i]) {
                digits[i] = value as u8;
                return Some(u32::from_be_bytes(digits));
            }
            let excess = value - u64::from(self.min[i]);
            let width = self.width(i + 1);
            digits[i] = self.min[i] + (excess % width) as u8;
            offset = excess / width;
        }
        None
    }

    fn longer(&self, range: Range) -> Range {
        let len = range.len + 1;
        Range {
            start: with_trail(range.start, len, self.min[len - 1]),
            end: with_trail(range.end, len, self.max[len - 1]),
            count: range.count * self.width(len),
            len,
        }
    }

    fn add(&mut self, range: Range) {
        if range.count != 0 {
            self.ranges[self.count] = range;
            self.count += 1;
        }
    }

    fn between(&mut self, lower: u32, upper: u32, middle: usize) -> Option<()> {
        let (lo_len, hi_len) = (length(lower), length(upper));
        if lo_len < middle || (lo_len < hi_len && lower == truncate(upper, lo_len)) {
            return None;
        }
        let mut left = [Range::default(); 5];
        let mut right = left;
        let mut lo = lower;
        for len in (middle + 1..=lo_len).rev() {
            let trail = byte(lo, len);
            let max = self.max[len - 1];
            if trail < max {
                left[len] = Range {
                    start: lo + unit(len),
                    end: with_trail(lo, len, max),
                    len,
                    count: u64::from(max - trail),
                };
            }
            lo = truncate(lo, len - 1);
        }
        let mut hi = upper;
        for len in (middle + 1..=hi_len).rev() {
            let trail = byte(hi, len);
            let min = self.min[len - 1];
            if trail > min {
                right[len] = Range {
                    start: with_trail(hi, len, min),
                    end: hi - unit(len),
                    len,
                    count: u64::from(trail - min),
                };
            }
            hi = truncate(hi, len - 1);
        }
        let start = lo.saturating_add(unit(middle));
        let end = hi.checked_sub(unit(middle))?;
        if start <= end {
            self.add(Range {
                start,
                end,
                len: middle,
                count: u64::from((end - start) / unit(middle)) + 1,
            });
        } else {
            for len in (middle + 1..=4).rev() {
                let (a, b) = (left[len], right[len]);
                if a.count == 0 || b.count == 0 {
                    continue;
                }
                let count = if a.end > b.start {
                    if b.end < a.start {
                        0
                    } else {
                        u64::from((b.end - a.start) / unit(len)) + 1
                    }
                } else if self.advance(a.end, len, 1) == Some(b.start) {
                    a.count + b.count
                } else {
                    continue;
                };
                left[len] = Range {
                    end: b.end,
                    count,
                    ..a
                };
                right[len].count = 0;
                left[middle + 1..len].fill(Range::default());
                right[middle + 1..len].fill(Range::default());
                break;
            }
        }
        for len in middle + 1..=4 {
            self.add(right[len]);
            self.add(left[len]);
        }
        (self.count != 0).then_some(())
    }

    fn select(&mut self, needed: u64) -> Option<()> {
        loop {
            let shortest = self.ranges[0].len;
            let mut remaining = needed;
            for i in 0..self.count {
                let range = &mut self.ranges[i];
                if range.len > shortest + 1 {
                    break;
                }
                if remaining <= range.count {
                    if range.len > shortest {
                        range.count = remaining;
                    }
                    self.count = i + 1;
                    self.ranges[..self.count].sort_unstable_by_key(|r| r.start);
                    return Some(());
                }
                remaining -= range.count;
            }
            if shortest == 4 {
                return None;
            }
            let nshort = self.ranges[..self.count].partition_point(|r| r.len == shortest);
            let short = &self.ranges[..nshort];
            let total: u64 = short.iter().map(|r| r.count).sum();
            let width = self.width(shortest + 1);
            if needed <= total * width {
                let start = short.iter().map(|r| r.start).min()?;
                let end = short.iter().map(|r| r.end).max()?;
                let longer = (needed - total).div_ceil(width - 1);
                let keep = total - longer;
                let lower = Range {
                    start,
                    end,
                    len: shortest,
                    count: keep,
                };
                if keep == 0 {
                    self.ranges[0] = self.longer(Range {
                        count: total,
                        ..lower
                    });
                    self.count = 1;
                } else {
                    self.ranges[0] = Range {
                        end: self.advance(start, shortest, keep - 1)?,
                        ..lower
                    };
                    self.ranges[1] = self.longer(Range {
                        start: self.advance(start, shortest, keep)?,
                        count: longer,
                        ..lower
                    });
                    self.count = 2;
                }
                return Some(());
            }
            for i in 0..nshort {
                self.ranges[i] = self.longer(self.ranges[i]);
            }
        }
    }
}

impl Iterator for WeightAllocation {
    type Item = u32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.current >= self.count {
            return None;
        }
        let range = self.ranges[self.current];
        self.ranges[self.current].count -= 1;
        if range.count == 1 {
            self.current += 1;
        } else {
            self.ranges[self.current].start = self.advance(range.start, range.len, 1)?;
        }
        Some(range.start)
    }
}
