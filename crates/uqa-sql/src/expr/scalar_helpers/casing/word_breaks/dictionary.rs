//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! ICU 76 dictionary subdivision for titlecasing. ICU4X supplies the same words and costs as serialized UTF-16 tries. Its segmenter uses different matching and boundary rules, so keep ICU4C's word selection here (icu4c/source/common/dictbe.cpp).

mod cjk;
mod southeast_asian;

use icu_collections::char16trie::Char16TrieIterator;
use icu_properties::props::Script;
use icu_provider::prelude::*;
use icu_segmenter::provider::{Baked, SegmenterDictionaryAutoV1, SegmenterDictionaryExtendedV1};
use uqa_core::{
    memory::{ProductionControl, ProductionVec},
    ValueRetentionError,
};
use zerovec::ZeroSlice;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Dictionary {
    Thai,
    Lao,
    Khmer,
    Myanmar,
    CJK,
}

impl Dictionary {
    pub(super) fn select(character: char, script: Script, complex: bool) -> Option<Self> {
        match script {
            Script::Thai if complex => Some(Self::Thai),
            Script::Lao if complex => Some(Self::Lao),
            Script::Khmer if complex => Some(Self::Khmer),
            Script::Myanmar if complex => Some(Self::Myanmar),
            Script::Han | Script::Hiragana | Script::Katakana => Some(Self::CJK),
            // The CJK engine also handles the shared prolonged sound and halfwidth voicing marks.
            _ if matches!(character, '\u{30fc}' | '\u{ff70}' | '\u{ff9e}' | '\u{ff9f}') => {
                Some(Self::CJK)
            }
            // ICU keeps Hangul syllables together. The root rules already isolate their run.
            _ => None,
        }
    }

    /// Add only internal breaks. A following letter from another script may belong to the last word.
    pub(super) fn subdivide(
        self,
        text: &str,
        base: usize,
        offsets: &mut ProductionVec<'_, usize>,
        control: &ProductionControl<'_>,
    ) -> Result<(), ValueRetentionError> {
        if text.is_empty() || text.chars().nth(1).is_none() {
            return Ok(());
        }
        if self == Self::CJK {
            cjk::subdivide(text, base, offsets, control)
        } else {
            southeast_asian::subdivide(self, text, base, offsets, control)
        }
    }

    /// ICU4X marker attributes from the compiled segmenter provider. The static payload is borrowed for the entire run.
    fn data(self) -> Trie {
        let attribute = match self {
            Self::Thai => "thaidict",
            Self::Lao => "laodict",
            Self::Khmer => "khmerdict",
            Self::Myanmar => "burmesedict",
            Self::CJK => "cjdict",
        };
        let request = DataRequest {
            id: DataIdentifierBorrowed::for_marker_attributes(
                DataMarkerAttributes::from_str_or_panic(attribute),
            ),
            metadata: DataRequestMetadata::default(),
        };
        let data = if self == Self::CJK {
            DataProvider::<SegmenterDictionaryAutoV1>::load(&Baked, request)
                .expect("compiled CJK dictionary")
                .payload
                .get_static()
        } else {
            DataProvider::<SegmenterDictionaryExtendedV1>::load(&Baked, request)
                .expect("compiled Southeast Asian dictionary")
                .payload
                .get_static()
        }
        .expect("compiled dictionary data is static");
        Trie(&data.trie_data)
    }
}

#[derive(Clone, Copy)]
struct Trie(&'static ZeroSlice<u16>);

impl Trie {
    fn cursor(self) -> Char16TrieIterator<'static> {
        Char16TrieIterator::new(self.0)
    }
}
