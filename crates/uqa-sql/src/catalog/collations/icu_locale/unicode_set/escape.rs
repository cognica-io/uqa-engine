//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode ICU character escapes, including UTF-16 surrogate pairs and standalone code units.

pub(super) fn escaped(input: &str) -> Option<(u32, &str)> {
    let (first, rest) = unit(input)?;
    if (0xd800..=0xdbff).contains(&first) {
        if let Some((second, tail)) = rest.strip_prefix('\\').and_then(unit) {
            if (0xdc00..=0xdfff).contains(&second) {
                return Some((0x10000 + ((first - 0xd800) << 10) + second - 0xdc00, tail));
            }
        }
    }
    Some((first, rest))
}

fn unit(input: &str) -> Option<(u32, &str)> {
    let mut chars = input.chars();
    let first = chars.next()?;
    let rest = chars.as_str();
    let (digits, radix, min, max, braced) = match first {
        'u' => (rest, 16, 4, 4, false),
        'U' => (rest, 16, 8, 8, false),
        'x' => match rest.strip_prefix('{') {
            Some(digits) => (digits, 16, 1, 8, true),
            None => (rest, 16, 1, 2, false),
        },
        '0'..='7' => (input, 8, 1, 3, false),
        other => {
            let scalar = match other {
                'a' => 7,
                'b' => 8,
                'e' => 0x1b,
                'f' => 0x0c,
                'n' => u32::from(b'\n'),
                'r' => u32::from(b'\r'),
                't' => u32::from(b'\t'),
                'v' => 0x0b,
                'c' if !rest.is_empty() => {
                    let next = chars.next()?;
                    return Some((u32::from(next) & 0x1f, chars.as_str()));
                }
                ch => u32::from(ch),
            };
            return Some((scalar, rest));
        }
    };
    let count = digits
        .bytes()
        .take(max)
        .take_while(|byte| char::from(*byte).is_digit(radix))
        .count();
    if count < min {
        return None;
    }
    let (digits, tail) = digits.split_at(count);
    let code = u32::from_str_radix(digits, radix).ok()?;
    let tail = if braced {
        tail.strip_prefix('}')?
    } else {
        tail
    };
    (code <= u32::from(char::MAX)).then_some((code, tail))
}
