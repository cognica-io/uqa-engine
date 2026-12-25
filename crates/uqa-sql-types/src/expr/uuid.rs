//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::error::Result;
use uqa_core::memory::{Produced, ProductionControl};
/// Format network-order UUID octets as canonical text under the original production allowance.
pub fn format_uuid_with_control(
    bytes: [u8; 16],
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    Ok(control.format(format_args!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ))?)
}
