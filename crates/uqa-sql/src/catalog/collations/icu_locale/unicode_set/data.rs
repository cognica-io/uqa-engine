//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrow the indexed ranges and names exported from ICU 76.1.

use std::cmp::Ordering;

const PROPERTIES: &[u8] = include_bytes!("icu76-set-properties.bin");
const NAMES: &[u8] = include_bytes!("icu76-set-names.bin");

fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().expect("packaged Unicode data word"))
}

fn section(data: &'static [u8], index: usize) -> &'static [u8] {
    let entry = &data[index * 4..];
    &data[word(entry) as usize..word(&entry[4..]) as usize]
}

fn entry(data: &'static [u8], key: &[u8]) -> Option<u32> {
    let keys = section(data, 0);
    let (values, _) = section(data, 1).as_chunks::<4>();
    let mut candidates = 0..values.len();
    while !candidates.is_empty() {
        let middle = candidates.start + candidates.len() / 2;
        match section(keys, middle).cmp(key) {
            Ordering::Less => candidates.start = middle + 1,
            Ordering::Greater => candidates.end = middle,
            Ordering::Equal => return Some(u32::from_le_bytes(values[middle])),
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    Range(u32, u32),
    Table(&'static [[u8; 8]]),
}

impl Class {
    pub(super) const EMPTY: Self = Self::Table(&[]);

    pub(super) fn contains(self, code: u32) -> bool {
        match self {
            Self::Range(first, last) => (first..=last).contains(&code),
            Self::Table(ranges) => {
                let next = ranges.partition_point(|row| word(&row[4..]) < code);
                ranges.get(next).is_some_and(|row| word(row) <= code)
            }
        }
    }
}

fn indexed_class(index: u32) -> Class {
    let section = section(section(PROPERTIES, 1), index as usize);
    Class::Table(section.as_chunks::<8>().0)
}

pub(super) fn property(key: &[u8]) -> Option<Class> {
    entry(section(PROPERTIES, 0), key).map(indexed_class)
}

pub(super) fn is_property_character(ch: char) -> bool {
    section(PROPERTIES, 8).get(ch as usize) == Some(&1)
}

pub(super) enum PropertyValue {
    Name,
    Number,
    /// The Unicode `Age` property records the version that assigned the code point.
    Age,
    CombiningClass(&'static [[u8; 4]]),
}

pub(super) fn property_value(key: &[u8]) -> Option<PropertyValue> {
    match entry(section(PROPERTIES, 7), key)? {
        0 => Some(PropertyValue::Name),
        1 => Some(PropertyValue::Number),
        2 => Some(PropertyValue::Age),
        id @ 3..=5 => Some(PropertyValue::CombiningClass(
            section(PROPERTIES, (id + 1) as usize).as_chunks::<4>().0,
        )),
        _ => unreachable!("packaged Unicode property kind"),
    }
}

pub(super) fn numeric(value: f64) -> Class {
    let rows = section(PROPERTIES, 2).as_chunks::<12>().0;
    let number = |row: &[u8; 12]| f64::from_le_bytes(row[..8].try_into().expect("binary64"));
    let index = rows.partition_point(|row| number(row) < value);
    rows.get(index)
        .filter(|row| number(row) == value)
        .map_or(Class::EMPTY, |row| indexed_class(word(&row[8..])))
}

pub(super) fn age(version: [u8; 4]) -> Class {
    let rows = section(PROPERTIES, 3).as_chunks::<8>().0;
    let count = rows.partition_point(|row| row[..4] <= version[..]);
    rows[..count]
        .last()
        .map_or(Class::EMPTY, |row| indexed_class(word(&row[4..])))
}

pub(super) fn combining(rows: &[[u8; 4]], value: u8) -> Class {
    indexed_class(u32::from_le_bytes(rows[usize::from(value)]))
}

pub(super) fn named_code_point(name: &[u8]) -> Option<u32> {
    if let Some(code) = entry(section(NAMES, 0), name) {
        return Some(code);
    }
    let extended = name.starts_with(b"<");
    let name = if extended {
        name.strip_suffix(b">")?
    } else {
        name
    };
    let separator = name.iter().rposition(|b| *b == b'-')? + 1;
    let (prefix, suffix) = name.split_at(separator);
    let id = entry(section(NAMES, 1), prefix)? as usize;
    if suffix.is_empty()
        || suffix.len() > (u32::BITS / 4) as usize
        || !suffix.iter().all(u8::is_ascii_hexdigit)
    {
        return None;
    }
    let hex = std::str::from_utf8(suffix).ok()?;
    let code = u32::from_str_radix(hex, 16).ok()?;
    let rows = section(section(NAMES, 2), id).as_chunks::<9>().0;
    let next = rows.partition_point(|row| word(&row[4..]) < code);
    let range = rows.get(next)?;
    (word(range) <= code && (extended || suffix.len() == usize::from(range[8]))).then_some(code)
}
