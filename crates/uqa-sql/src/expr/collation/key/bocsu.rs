//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Binary ordered compression of the NFD scalars at ICU's identical level.

use super::{Key, SQLError};

const TAIL: i32 = 253;
const TWO: i32 = 42 * TAIL + 41;
const THREE: i32 = 3 * TAIL * TAIL + 2 * TAIL + (TAIL - 1);

pub(super) fn write(key: &mut Key<'_>, scalars: &[char]) -> Result<(), SQLError> {
    let mut previous = 0;
    for &scalar in scalars {
        key.control.check()?;
        if scalar == '\u{fffe}' {
            key.byte(2)?;
            previous = 0;
            continue;
        }
        let origin = if (0x4e00..0xa000).contains(&previous) {
            0x9fff - TWO
        } else {
            (previous & !0x7f) + 80
        };
        let current = scalar as i32;
        difference(key, current - origin)?;
        previous = current;
    }
    Ok(())
}

fn difference(key: &mut Key<'_>, delta: i32) -> Result<(), SQLError> {
    if (-80..=80).contains(&delta) {
        return key.byte((129 + delta) as u8);
    }
    let (tails, start) = if delta >= -TWO - 1 && delta <= TWO {
        (1, if delta < 0 { 49 } else { 210 })
    } else if delta >= -THREE - 1 && delta <= THREE {
        (2, if delta < 0 { 7 } else { 252 })
    } else {
        (3, if delta < 0 { 3 } else { 255 })
    };
    let mut encoded = [0; 4];
    let mut quotient = delta;
    for byte in encoded[1..=tails].iter_mut().rev() {
        *byte = (3 + quotient.rem_euclid(TAIL)) as u8;
        quotient = quotient.div_euclid(TAIL);
    }
    encoded[0] = if tails == 3 {
        start
    } else {
        (start as i32 + quotient) as u8
    };
    Ok(key.bytes.extend_from_slice(&encoded[..=tails])?)
}
