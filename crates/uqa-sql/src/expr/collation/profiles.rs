//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The package builder and SQL request the same ICU data identifiers for each collator.

use icu_provider::{DataError, DataIdentifierCow, DataMarkerAttributes};

pub(super) struct CollationProfile {
    pub locale: &'static str,
    pub properties: &'static str,
    data_locale: &'static str,
    attributes: &'static str,
}

impl CollationProfile {
    pub fn all() -> impl Iterator<Item = Self> {
        include_str!("icu76-profiles.tsv").lines().map(|row| {
            let mut fields = row.split('\t');
            let locale = fields.next().expect("collator locale");
            let properties = fields.next().unwrap_or_default();
            let (data_locale, attributes) = fields
                .next()
                .and_then(|id| id.split_once('/'))
                .unwrap_or((locale, ""));
            Self {
                locale,
                properties,
                data_locale,
                attributes,
            }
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
}
