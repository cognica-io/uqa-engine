//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retained scoring parameter catalogs and their original image signature.
mod input;
pub use input::ScoringParameterCatalogInput;
const SIGNATURE: u64 = u64::from_le_bytes(*b"UQASCP01");
pub type ScoringParameters = super::encoded::EncodedCatalog<SIGNATURE>;
pub type CapturedScoringParameters = super::encoded::CapturedCatalog<SIGNATURE>;

#[cfg(test)]
mod image {
    mod tests;
}
#[cfg(test)]
mod tests;
