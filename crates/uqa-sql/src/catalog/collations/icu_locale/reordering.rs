//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reorder the primary-weight ranges assigned by the ICU root collation.

use super::{collator_error, ProductionControl, SQLError, VARIABLE_GROUPS};
use icu_collator::provider::CollationReordering;
use icu_locale_core::extensions::unicode::Value;
use icu_properties::{props::Script, PropertyParser};
use uqa_core::memory::{Produced, ProductionVec};
use zerovec::{ule::AsULE, ZeroSlice, ZeroVec};

// ICU's UCol root format reserves sixteen indices after the scripts. The first eight
// are reorder groups. The last two mark the reserved primary space on either side of Latin.
const SPECIAL_SLOTS: usize = 16;
const SPECIAL_GROUPS: usize = 8;
const BEFORE_LATIN: usize = 14;
const AFTER_LATIN: usize = 15;
const MAX_RANGES: usize = 256;
// In ICU's reorder codes the digit group follows the four variable groups.
const DIGIT_GROUP: usize = VARIABLE_GROUPS.len();

#[derive(Clone, Copy, PartialEq, Eq)]
enum Code {
    Script(Script),
    Group(usize),
}

impl Code {
    fn parse(word: &str, from_rule: bool) -> Option<Self> {
        if let Some(&(_, group)) = VARIABLE_GROUPS
            .iter()
            .find(|(name, _)| word.eq_ignore_ascii_case(name))
        {
            return Some(Self::Group(group as usize));
        }
        if word.eq_ignore_ascii_case("digit") {
            return Some(Self::Group(DIGIT_GROUP));
        }
        if from_rule && word.eq_ignore_ascii_case("others") {
            return Some(Self::Script(Script::Unknown));
        }
        if !from_rule && word.len() != 4 {
            return None;
        }
        PropertyParser::<Script>::new()
            .get_loose(word)
            .map(Self::Script)
    }
}

struct ScriptRanges {
    indices: &'static ZeroSlice<u16>,
    starts: &'static ZeroSlice<u16>,
    scripts: usize,
}

pub(crate) fn script_first_primary(script: Script) -> u32 {
    let ranges = ScriptRanges::root();
    (ranges.start(ranges.index(Code::Script(script))) as u32) << 16
}

impl ScriptRanges {
    fn root() -> Self {
        let data = ZeroSlice::<u16>::parse_bytes(include_bytes!("icu76-script-ranges.bin"))
            .expect("validated ICU root script ranges");
        let scripts = usize::from(data.get(0).expect("ICU script count"));
        let split = 1 + scripts + SPECIAL_SLOTS;
        Self {
            indices: data.get_subslice(1..split).expect("ICU script indices"),
            starts: data
                .get_subslice(split..data.len())
                .expect("ICU primary boundaries"),
            scripts,
        }
    }

    fn start(&self, index: usize) -> i32 {
        i32::from(
            self.starts
                .get(index)
                .expect("validated ICU primary boundary"),
        )
    }

    fn index(&self, code: Code) -> usize {
        let slot = match code {
            Code::Group(group) => self.scripts + group,
            Code::Script(script) => {
                let slot = usize::from(script.to_icu4c_value());
                if slot >= self.scripts {
                    return 0;
                }
                slot
            }
        };
        usize::from(self.indices.get(slot).unwrap_or(0))
    }

    /// Preserve the low byte of each boundary when several scripts share a primary lead byte.
    fn place(&self, leads: &mut [i32], index: usize, boundary: i32, high: bool) -> i32 {
        let start = self.start(index);
        let end = self.start(index + 1);
        let width = (end & !0xff) - (start & !0xff);
        if high {
            let limit = (boundary & !0xff) - (i32::from((end & 0xff) > (boundary & 0xff)) << 8);
            let low = limit - width;
            leads[index] = low >> 8;
            low | (start & 0xff)
        } else {
            let low = (boundary & !0xff) + (i32::from((start & 0xff) < (boundary & 0xff)) << 8);
            leads[index] = low >> 8;
            (low + width) | (end & 0xff)
        }
    }

    fn place_codes(
        &self,
        codes: &[Code],
        specials: u8,
        keep_latin: bool,
    ) -> Result<[i32; MAX_RANGES], &'static str> {
        let mut leads = [0; MAX_RANGES];
        let last = self.starts.len() - 1;
        if codes.is_empty() || codes == [Code::Script(Script::Unknown)] {
            for (index, lead) in leads.iter_mut().enumerate().take(last) {
                *lead = self.start(index) >> 8;
            }
            return Ok(leads);
        }
        let mut low = self.start(1);
        let mut high = self.start(last);
        for group in [BEFORE_LATIN, AFTER_LATIN] {
            let index = self.index(Code::Group(group));
            if index != 0 {
                leads[index] = -1;
            }
        }
        for group in 0..SPECIAL_GROUPS {
            let index = self.index(Code::Group(group));
            if index != 0 && specials & (1 << group) == 0 {
                low = self.place(&mut leads, index, low, false);
            }
        }
        let skipped =
            if keep_latin && specials == 0 && codes.first() == Some(&Code::Script(Script::Latin)) {
                let start = self.start(self.index(Code::Script(Script::Latin)));
                let skipped = start - low;
                low = start;
                skipped
            } else {
                0
            };
        let others = codes
            .iter()
            .position(|code| *code == Code::Script(Script::Unknown));
        let mut place_code = |code: &Code, boundary: &mut i32, high: bool| {
            let index = self.index(*code);
            if *code == Code::Script(Script::Unknown) || (index != 0 && leads[index] != 0) {
                return Err("U_ILLEGAL_ARGUMENT_ERROR");
            }
            if index != 0 {
                *boundary = self.place(&mut leads, index, *boundary, high);
            }
            Ok(())
        };
        for code in &codes[..others.unwrap_or(codes.len())] {
            place_code(code, &mut low, false)?;
        }
        if let Some(middle) = others {
            for code in codes[middle + 1..].iter().rev() {
                place_code(code, &mut high, true)?;
            }
        }
        for index in 1..last {
            if leads[index] == 0 {
                if others.is_none() {
                    low = low.max(self.start(index));
                }
                low = self.place(&mut leads, index, low, false);
            }
        }
        if low <= high {
            Ok(leads)
        } else if keep_latin && low - (skipped & !0xff) <= high {
            self.place_codes(codes, specials, false)
        } else {
            Err("U_BUFFER_OVERFLOW_ERROR")
        }
    }

    fn offsets(
        &self,
        leads: &[i32; MAX_RANGES],
        control: &ProductionControl<'_>,
    ) -> Result<Produced<CollationReordering<'static>>, SQLError> {
        // Both the locale data and a declared order use ICU's (exclusive limit, signed offset) pairs.
        let mut ranges = ProductionVec::new(*control);
        let mut table = ProductionVec::new(*control);
        let mut previous = 0_i32;
        let mut byte = 0_usize;
        let mut last_limit = 0;
        let mut has_split_byte = false;
        for (index, &lead) in leads.iter().enumerate().take(self.starts.len()).skip(1) {
            let start = self.start(index);
            let offset = if index + 1 == self.starts.len() {
                0
            } else if lead < 0 {
                previous
            } else {
                lead - (start >> 8)
            };
            if previous == offset {
                continue;
            }
            has_split_byte |= start & 0xff != 0;
            if has_split_byte {
                let limit = u32::try_from(start).expect("nonnegative primary boundary") << 16;
                ranges.push_copy((limit | u32::from(previous as u16)).to_unaligned())?;
                last_limit = limit;
            }
            while byte < (start >> 8) as usize {
                table.push_copy((byte as i32 + previous) as u8)?;
                byte += 1;
            }
            if start & 0xff != 0 && byte == (start >> 8) as usize {
                table.push_copy(0)?;
                byte += 1;
            }
            previous = offset;
        }
        while byte < 256 {
            table.push_copy(byte as u8)?;
            byte += 1;
        }
        let (table, table_memory) = table.finish()?.into_parts();
        let (ranges, range_memory) = ranges.finish()?.into_parts();
        Ok(control.finish(
            CollationReordering {
                min_high_no_reorder: last_limit,
                reorder_table: ZeroVec::new_owned(table),
                reorder_ranges: ZeroVec::new_owned(ranges),
            },
            control.combine(table_memory, range_memory),
        )?)
    }
}

pub(super) fn locale_order(
    locale: &str,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<CollationReordering<'static>>, SQLError> {
    // ICU's locale-keyword parser has a 1024-byte buffer including the terminating zero.
    let count = value.subtag_count();
    if count == 0 || count > ScriptRanges::root().scripts + VARIABLE_GROUPS.len() + 1 {
        return Err(super::invalid(locale));
    }
    let words = (0..count).map(|index| value.get_subtag(index).expect("subtag in range").as_str());
    if count - 1 + words.clone().map(str::len).sum::<usize>() >= 1024 {
        return Err(super::invalid(locale));
    }
    compile(locale, None, words, control)
}

pub(super) fn compile<'a>(
    locale: &str,
    rules: Option<&str>,
    words: impl Iterator<Item = &'a str>,
    control: &ProductionControl<'_>,
) -> Result<Produced<CollationReordering<'static>>, SQLError> {
    let mut codes = ProductionVec::new(*control);
    let mut specials = 0_u8;
    for word in words {
        let code = Code::parse(word, rules.is_some()).ok_or_else(|| {
            collator_error(
                locale,
                rules,
                if rules.is_some() && !word.is_ascii() {
                    "U_INVARIANT_CONVERSION_ERROR"
                } else if rules.is_some() {
                    "U_INVALID_FORMAT_ERROR"
                } else {
                    "U_ILLEGAL_ARGUMENT_ERROR"
                },
            )
        })?;
        if let Code::Group(group) = code {
            specials |= 1 << group;
        }
        codes.push_copy(code)?;
    }
    let root = ScriptRanges::root();
    let leads = root
        .place_codes(&codes, specials, true)
        .map_err(|message| collator_error(locale, rules, message))?;
    root.offsets(&leads, control)
}
