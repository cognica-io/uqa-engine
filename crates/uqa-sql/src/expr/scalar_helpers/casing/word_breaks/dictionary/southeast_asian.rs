//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! ICU 76's Thai, Lao, Khmer and Burmese break engines share a three-word lookahead, resynchronization at candidate word starts and trailing mark handling.

use super::super::BATCH;
use super::{Dictionary, Trie};
use icu_collections::char16trie::TrieResult;
use icu_properties::{
    props::{GeneralCategory, GeneralCategoryGroup},
    CodePointMapData,
};
use uqa_core::{
    memory::{ProductionControl, ProductionVec},
    ValueRetentionError,
};

/// `PossibleWord`'s bound on dictionary entries nested under one prefix.
const POSSIBLE_WORDS: usize = 20;
const MIN_SPAN: usize = 2 * 2;
const ROOT_COMBINE_THRESHOLD: usize = 3;
const PREFIX_COMBINE_THRESHOLD: usize = 3;

#[derive(Clone, Copy, Default)]
struct Word {
    bytes: usize,
    scalars: usize,
}

#[derive(Default)]
struct Candidates {
    words: [Word; POSSIBLE_WORDS],
    count: usize,
    prefix: usize,
}

impl Trie {
    fn candidates(self, text: &str) -> Candidates {
        let mut result = Candidates::default();
        let mut cursor = self.cursor();
        for (index, c) in text.char_indices() {
            // DictionaryMatcher counts the character that ended the search in the prefix.
            result.prefix += 1;
            match cursor.next(c) {
                TrieResult::NoMatch => break,
                TrieResult::NoValue => {}
                value => {
                    result.words[result.count] = Word {
                        bytes: index + c.len_utf8(),
                        scalars: result.prefix,
                    };
                    result.count += 1;
                    if result.count == POSSIBLE_WORDS || matches!(value, TrieResult::FinalValue(_))
                    {
                        break;
                    }
                }
            }
        }
        result
    }

    /// Prefer the first complete three-word path in longest-first order. Keep the last two-word path if none reaches a third word.
    fn choose(self, text: &str) -> Word {
        let first = self.candidates(text);
        let mut best = first.words[first.count.saturating_sub(1)];
        if first.count < 2 || best.bytes == text.len() {
            return best;
        }
        for &word in first.words[..first.count].iter().rev() {
            let rest = &text[word.bytes..];
            let second = self.candidates(rest);
            for next in second.words[..second.count].iter().rev() {
                best = word;
                if next.bytes == rest.len() || self.candidates(&rest[next.bytes..]).count > 0 {
                    return best;
                }
            }
        }
        best
    }
}

impl Dictionary {
    /// ICU's script-specific end and beginning sets within a complex-context run.
    fn can_split(self, left: char, right: char) -> bool {
        match self {
            Self::Thai => {
                !matches!(left, '\u{0e31}' | '\u{0e40}'..='\u{0e44}')
                    && matches!(right, '\u{0e01}'..='\u{0e2e}' | '\u{0e40}'..='\u{0e44}')
            }
            Self::Lao => {
                !matches!(left, '\u{0ec0}'..='\u{0ec4}')
                    && matches!(right, '\u{0e81}'..='\u{0eae}' | '\u{0edc}'..='\u{0edd}' | '\u{0ec0}'..='\u{0ec4}')
            }
            Self::Khmer => left != '\u{17d2}' && matches!(right, '\u{1780}'..='\u{17b3}'),
            Self::Myanmar => matches!(right, '\u{1000}'..='\u{102a}'),
            Self::CJK => unreachable!("CJK uses weighted paths"),
        }
    }

    fn word_end(
        self,
        text: &str,
        trie: Trie,
        control: &ProductionControl<'_>,
    ) -> Result<usize, ValueRetentionError> {
        let word = trie.choose(text);
        let mut end = word.bytes;
        if end < text.len() && word.scalars < ROOT_COMBINE_THRESHOLD {
            let next = trie.candidates(&text[end..]);
            if next.count == 0 && (end == 0 || next.prefix < PREFIX_COMBINE_THRESHOLD) {
                // Absorb an unknown run until a legal boundary followed by a known word.
                for (i, left) in text[end..].chars().enumerate() {
                    if i.is_multiple_of(BATCH) {
                        control.check()?;
                    }
                    end += left.len_utf8();
                    let rest = &text[end..];
                    if rest
                        .chars()
                        .next()
                        .is_some_and(|right| self.can_split(left, right))
                        && trie.candidates(rest).count > 0
                    {
                        break;
                    }
                }
            }
        }
        let categories = CodePointMapData::<GeneralCategory>::new();
        for (i, c) in text[end..].chars().enumerate() {
            if !GeneralCategoryGroup::Mark.contains(categories.get(c)) {
                break;
            }
            if i.is_multiple_of(BATCH) {
                control.check()?;
            }
            end += c.len_utf8();
        }
        if self == Self::Thai && end < text.len() && trie.candidates(&text[end..]).count == 0 {
            end = thai_suffix_end(text, end);
        }
        Ok(end)
    }
}

/// One PAIYANNOI and one MAIYAMOK may belong to the preceding word. Neither may repeat within that suffix.
fn thai_suffix_end(text: &str, mut end: usize) -> usize {
    const PAIYANNOI: char = '\u{0e2f}';
    const MAIYAMOK: char = '\u{0e46}';
    if text[end..].starts_with(PAIYANNOI) && !text[..end].ends_with([PAIYANNOI, MAIYAMOK]) {
        end += PAIYANNOI.len_utf8();
    }
    if text[end..].starts_with(MAIYAMOK) && !text[..end].ends_with(MAIYAMOK) {
        end += MAIYAMOK.len_utf8();
    }
    end
}

pub(super) fn subdivide(
    dictionary: Dictionary,
    text: &str,
    base: usize,
    offsets: &mut ProductionVec<'_, usize>,
    control: &ProductionControl<'_>,
) -> Result<(), ValueRetentionError> {
    // Thai advances over the minimum span before checking for an end. Other engines admit an exact span.
    let required = MIN_SPAN + usize::from(dictionary == Dictionary::Thai);
    if text.chars().take(required).count() < required {
        return Ok(());
    }
    let trie = dictionary.data();
    let mut position = 0;
    while position < text.len() {
        position += dictionary.word_end(&text[position..], trie, control)?;
        if position < text.len() {
            offsets.push_copy(base + position)?;
        }
    }
    Ok(())
}
