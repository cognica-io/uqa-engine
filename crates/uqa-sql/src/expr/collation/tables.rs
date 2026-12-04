//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Load the immutable ICU 76.1 collation tables with Unihan primary weights.

use super::elements::JAMO_COUNT;
use crate::catalog::collations::ICUOrdering;
use crate::SQLError;
use icu_collator::{
    options::{MaxVariable, Strength},
    preferences::CollationCaseFirst,
    provider::{
        CollationData, CollationDiacriticsV1, CollationJamoV1, CollationReordering,
        CollationReorderingV1, CollationRootV1, CollationSpecialPrimariesV1, CollationTailoringV1,
    },
};
use icu_provider::{
    buf::AsDeserializingBufferProvider, DataError, DataIdentifierBorrowed, DataLocale, DataPayload,
    DataProvider, DataRequest,
};
use icu_provider_blob::BlobDataProvider;
use std::sync::{LazyLock, OnceLock};
use zerovec::{ule::AsULE, ZeroSlice};

/// ICU selects primary compression using the original lead byte before script reordering.
pub(super) fn primary_is_compressible(primary: u32) -> bool {
    const FLAGS: &[u8; 256] = include_bytes!("icu76-primary-compression.bin");
    FLAGS[usize::from(primary.to_be_bytes()[0])] != 0
}

struct RootTables {
    root: DataPayload<CollationRootV1>,
    jamo: DataPayload<CollationJamoV1>,
    diacritics: DataPayload<CollationDiacriticsV1>,
    special: DataPayload<CollationSpecialPrimariesV1>,
    provider: BlobDataProvider,
}

impl RootTables {
    pub fn get() -> Result<&'static Self, SQLError> {
        static TABLES: LazyLock<Result<RootTables, DataError>> = LazyLock::new(|| {
            let provider =
                BlobDataProvider::try_new_from_static_blob(include_bytes!("icu76.postcard"))?;
            let data = provider.as_deserializing();
            let request = DataRequest::default();
            Ok(RootTables {
                root: data.load(request)?.payload,
                jamo: data.load(request)?.payload,
                diacritics: data.load(request)?.payload,
                special: data.load(request)?.payload,
                provider,
            })
        });
        TABLES.as_ref().map_err(|error| {
            SQLError::Internal(format!("read packaged Unicode collation data: {error}"))
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SecondaryOrder {
    Forward,
    Backward,
}

pub(super) struct LocaleTables {
    tailoring: Option<DataPayload<CollationTailoringV1>>,
    diacritics: Option<DataPayload<CollationDiacriticsV1>>,
    reordering: Option<DataPayload<CollationReorderingV1>>,
    pub secondary: SecondaryOrder,
    pub upper_first: bool,
    pub variable_limit: u32,
    normalize: bool,
    lithuanian_dot: bool,
}

struct Profile {
    locale: &'static str,
    properties: &'static str,
    tables: OnceLock<Result<LocaleTables, DataError>>,
}

static PROFILES: LazyLock<Vec<Profile>> = LazyLock::new(|| {
    include_str!("icu76-profiles.tsv")
        .lines()
        .map(|line| {
            let (locale, properties) = line.split_once('\t').unwrap_or((line, ""));
            Profile {
                locale,
                properties,
                tables: OnceLock::new(),
            }
        })
        .collect()
});

impl LocaleTables {
    pub fn get(locale: &str) -> Result<&'static Self, SQLError> {
        let index = PROFILES
            .binary_search_by_key(&locale, |profile| profile.locale)
            .map_err(|_| SQLError::Internal(format!("missing ICU sort data for {locale}")))?;
        let profile = &PROFILES[index];
        let root = RootTables::get()?;
        profile
            .tables
            .get_or_init(|| Self::load(root, profile))
            .as_ref()
            .map_err(|error| {
                SQLError::Internal(format!(
                    "read packaged collation data for {locale}: {error}"
                ))
            })
    }

    fn load(root: &RootTables, profile: &Profile) -> Result<Self, DataError> {
        let provider = root.provider.as_deserializing();
        let locale: DataLocale = profile
            .locale
            .parse()
            .map_err(|_| DataError::custom("invalid packaged ICU sort locale"))?;
        let request = DataRequest {
            id: DataIdentifierBorrowed::for_locale(&locale),
            ..Default::default()
        };
        let has = |name| {
            profile
                .properties
                .split_ascii_whitespace()
                .any(|prop| prop == name)
        };
        let variable_limit = if has("shift-punctuation") {
            let last = root
                .special
                .get()
                .last_primaries
                .get(MaxVariable::Punctuation as usize)
                .ok_or_else(|| DataError::custom("missing punctuation group limit"))?;
            u32::from(last) << 16
        } else {
            0
        };
        let reordering: Option<DataPayload<CollationReorderingV1>> = has("reordering")
            .then(|| provider.load(request).map(|data| data.payload))
            .transpose()?;
        if reordering
            .as_ref()
            .is_some_and(|data| data.get().reorder_table.len() != 256)
        {
            return Err(DataError::custom("invalid primary lead table width"));
        }
        Ok(Self {
            tailoring: has("tailoring")
                .then(|| provider.load(request).map(|data| data.payload))
                .transpose()?,
            diacritics: has("diacritics")
                .then(|| provider.load(request).map(|data| data.payload))
                .transpose()?,
            reordering,
            secondary: if has("backward-secondary") {
                SecondaryOrder::Backward
            } else {
                SecondaryOrder::Forward
            },
            upper_first: has("upper-first"),
            normalize: has("normalization"),
            lithuanian_dot: has("lithuanian-dot"),
            variable_limit,
        })
    }

    pub fn elements(&self) -> Result<ElementTables<'_>, SQLError> {
        let root = RootTables::get()?;
        let jamo = root
            .jamo
            .get()
            .ce32s
            .as_ule_slice()
            .try_into()
            .map_err(|_| SQLError::Internal("packaged ICU Jamo width".into()))?;
        Ok(ElementTables {
            root: root.root.get(),
            tailoring: self
                .tailoring
                .as_ref()
                .map_or(root.root.get(), DataPayload::get),
            diacritics: &self
                .diacritics
                .as_ref()
                .unwrap_or(&root.diacritics)
                .get()
                .secondaries,
            jamo,
            normalize: self.normalize,
            lithuanian_dot: self.lithuanian_dot,
            numeric_primary: None,
        })
    }

    /// Resolve declarative overrides against the installed locale and Unicode tables before walking the two strings.
    pub(super) fn levels<'a>(
        &'a self,
        options: Option<&'a ICUOrdering>,
    ) -> Result<ComparisonLevels<'a>, SQLError> {
        let strength = options
            .and_then(|o| o.strength)
            .unwrap_or(Strength::Tertiary);
        let case_first = options
            .and_then(|o| o.case_first)
            .unwrap_or(if self.upper_first {
                CollationCaseFirst::Upper
            } else {
                CollationCaseFirst::False
            });
        let variable_limit = match options.and_then(|o| o.alternate_shifted) {
            Some(false) => 0,
            shifted if shifted == Some(true) || self.variable_limit != 0 => {
                let group = options
                    .and_then(|o| o.max_variable)
                    .unwrap_or(MaxVariable::Punctuation);
                RootTables::get()?
                    .special
                    .get()
                    .last_primaries
                    .get(group as usize)
                    .map(|value| u32::from(value) << 16)
                    .ok_or_else(|| SQLError::Internal("missing ICU variable group limit".into()))?
            }
            _ => 0,
        };
        let mut elements = self.elements()?;
        if let Some(normalize) = options.and_then(|o| o.normalization) {
            elements.normalize = normalize;
        }
        if options.and_then(|o| o.numeric) == Some(true) {
            elements.numeric_primary = Some(RootTables::get()?.special.get().numeric_primary);
        }
        Ok(ComparisonLevels {
            reordering: options
                .and_then(|o| o.reordering.as_deref())
                .or_else(|| self.reordering.as_ref().map(DataPayload::get)),
            elements,
            variable_limit,
            strength,
            case_first,
            case_level: options.and_then(|o| o.case_level).unwrap_or(false),
            backwards: options
                .and_then(|o| o.backwards)
                .unwrap_or(self.secondary == SecondaryOrder::Backward),
        })
    }
}

pub(super) struct ComparisonLevels<'a> {
    reordering: Option<&'a CollationReordering<'a>>,
    pub elements: ElementTables<'a>,
    pub variable_limit: u32,
    pub strength: Strength,
    pub case_first: CollationCaseFirst,
    pub case_level: bool,
    pub backwards: bool,
}

impl ComparisonLevels<'_> {
    pub fn primary(&self, primary: u32) -> u32 {
        let Some(data) = self.reordering else {
            return primary;
        };
        let lead = data
            .reorder_table
            .get((primary >> 24) as usize)
            .expect("validated 256 primary lead bytes");
        if lead != 0 || primary <= super::elements::NO_CE_PRIMARY {
            return (u32::from(lead) << 24) | (primary & 0x00ff_ffff);
        }
        if primary < data.min_high_no_reorder {
            let end = primary | 0xffff;
            if let Some(range) = data.reorder_ranges.iter().find(|&range| end < range) {
                return primary.wrapping_add(range << 24);
            }
        }
        primary
    }
}

#[derive(Clone, Copy)]
pub(super) struct ElementTables<'a> {
    pub root: &'a CollationData<'a>,
    pub tailoring: &'a CollationData<'a>,
    pub jamo: &'a [<u32 as AsULE>::ULE; JAMO_COUNT],
    pub diacritics: &'a ZeroSlice<u16>,
    pub normalize: bool,
    pub lithuanian_dot: bool,
    pub numeric_primary: Option<u8>,
}
