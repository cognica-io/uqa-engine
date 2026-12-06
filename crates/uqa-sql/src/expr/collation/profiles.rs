//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The package builder and SQL request the same ICU data identifiers for each collator.

use icu_provider::{DataError, DataIdentifierCow, DataMarkerAttributes};

pub(super) struct CollationProfile {
    pub locale: &'static str,
    properties: &'static str,
    data_locale: &'static str,
    attributes: &'static str,
}

#[derive(Clone, Copy)]
pub(super) enum CollationProperty {
    Tailoring,
    Reordering,
    Diacritics,
    Normalization,
    UpperFirst,
    BackwardSecondary,
    ShiftPunctuation,
    LithuanianDot,
}

pub(super) struct CollationProperties(u8);

impl CollationProperties {
    pub fn contains(&self, property: CollationProperty) -> bool {
        self.0 & (1 << property as u8) != 0
    }
}

impl CollationProfile {
    /// Pair each runtime profile with its resource in the ICU Unihan export.
    pub fn all() -> impl Iterator<Item = (Self, &'static str)> {
        include_str!("icu76-profiles.tsv").lines().map(|row| {
            let mut fields = row.split('\t');
            let locale = fields.next().expect("collator locale");
            let source = fields.next().expect("ICU collation resource");
            let properties = fields.next().unwrap_or_default();
            let (data_locale, attributes) = fields
                .next()
                .and_then(|id| id.split_once('/'))
                .unwrap_or((locale, ""));
            let profile = Self {
                locale,
                properties,
                data_locale,
                attributes,
            };
            (profile, source)
        })
    }

    pub fn data_id(&self) -> Result<DataIdentifierCow<'static>, DataError> {
        let locale = self.data_locale.parse().map_err(|_| {
            DataError::custom("invalid ICU resource locale").with_display_context(&self.locale)
        })?;
        let attributes = DataMarkerAttributes::try_from_str(self.attributes).map_err(|_| {
            DataError::custom("invalid ICU resource attributes").with_display_context(&self.locale)
        })?;
        Ok(DataIdentifierCow::from_borrowed_and_owned(
            attributes, locale,
        ))
    }

    pub fn properties(&self) -> Result<CollationProperties, DataError> {
        let mut bits = 0;
        for name in self.properties.split_ascii_whitespace() {
            let property = match name {
                "tailoring" => CollationProperty::Tailoring,
                "reordering" => CollationProperty::Reordering,
                "diacritics" => CollationProperty::Diacritics,
                "normalization" => CollationProperty::Normalization,
                "upper-first" => CollationProperty::UpperFirst,
                "backward-secondary" => CollationProperty::BackwardSecondary,
                "shift-punctuation" => CollationProperty::ShiftPunctuation,
                "lithuanian-dot" => CollationProperty::LithuanianDot,
                _ => {
                    return Err(
                        DataError::custom("unknown collation property").with_display_context(name)
                    )
                }
            };
            bits |= 1 << property as u8;
        }
        Ok(CollationProperties(bits))
    }
}
