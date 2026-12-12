//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A byte position in a write-ahead log.

use std::fmt;

/// All unsigned 64-bit positions are representable, including the zero position.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct LogSequenceNumber(pub u64);

impl LogSequenceNumber {
    /// Read two hexadecimal 32-bit words in `PostgreSQL`'s LSN notation.
    pub fn parse(text: &str) -> Option<Self> {
        fn word(s: &str) -> Option<u32> {
            if s.len() > size_of::<u32>() * 2 || !s.as_bytes().first()?.is_ascii_hexdigit() {
                return None;
            }
            u32::from_str_radix(s, 16).ok()
        }
        let (high, low) = text.split_once('/')?;
        Some(Self(
            (u64::from(word(high)?) << u32::BITS) | u64::from(word(low)?),
        ))
    }
}

impl fmt::Display for LogSequenceNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:X}/{:X}",
            self.0 >> u32::BITS,
            self.0 & u64::from(u32::MAX)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::LogSequenceNumber as LSN;

    #[test]
    fn hexadecimal_words_keep_the_entire_unsigned_range() {
        for (text, position, expected) in [
            ("0000/00", 0, "0/0"),
            ("0/ffffffff", u64::from(u32::MAX), "0/FFFFFFFF"),
            ("1/0", 1u64 << 32, "1/0"),
            ("80000000/AbC", (1u64 << 63) + 0xabc, "80000000/ABC"),
            ("ffffffff/ffffffff", u64::MAX, "FFFFFFFF/FFFFFFFF"),
        ] {
            let lsn = LSN(position);
            assert_eq!(LSN::parse(text), Some(lsn));
            assert_eq!(lsn.to_string(), expected);
        }
        for s in [
            "",
            "/0",
            "0/",
            "0",
            "0/0/0",
            "+0/1",
            "1/+0",
            " ff/0",
            "A/0 ",
            "A/000000000",
            "000000000/B",
            "0/0x2",
        ] {
            assert_eq!(LSN::parse(s), None, "{s}");
        }
    }
}
