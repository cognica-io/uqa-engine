//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Case mapping through the provider of a call's input collation, as `PostgreSQL` 18's `str_tolower`, `str_toupper`, `str_initcap` and `str_casefold` select it (`formatting.c`, `pg_locale_builtin.c`, `pg_locale_icu.c`). Mappings admit their destination before writing into it. The builtin and root providers map ASCII runs bytewise. Installed ICU locales use whole strings to preserve language-specific context. Both cancellation scopes are observed once per bounded chunk of input.

mod characters;
mod output;
mod word_breaks;

use crate::catalog::collations::{builtin_collation_ctype, libc::LibcLocale, CollationCtype};
use crate::SQLError;
use characters::{CaseKind, FinalSigmaRule, UnicodeCharacters};
use output::MappedOutput;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionString},
    ValueRetentionError,
};

/// Input bytes mapped between cancellation checks.
const CHUNK: usize = 4096;

/// ICU words titlecased between cancellation checks.
const WORDS: usize = 256;

/// The case-mapping behavior that a determinate input collation selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::expr) struct CaseMapping<'a> {
    ctype: CollationCtype<'a>,
}

impl CaseMapping<'static> {
    /// Select the provider of `collation`, which is `PostgreSQL`'s `inputcollid`. An indeterminate collation (zero) reports the function-specific `42P22` diagnostic that `subject` names, such as `lower() function` or `ILIKE`.
    pub(in crate::expr) fn select(collation: u32, subject: &str) -> Result<Self, SQLError> {
        if collation == 0 {
            return Err(crate::catalog::collations::indeterminate_error(subject));
        }
        let ctype = builtin_collation_ctype(collation)
            .ok_or_else(|| crate::catalog::collations::missing_error(collation))?;
        Ok(Self { ctype })
    }
}

impl<'a> CaseMapping<'a> {
    pub(in crate::expr) fn new(ctype: CollationCtype<'a>) -> Self {
        Self { ctype }
    }

    pub(in crate::expr) fn lowercase(
        self,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, SQLError> {
        self.map(text, CaseKind::Lower, control)
    }

    pub(in crate::expr) fn uppercase(
        self,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, SQLError> {
        self.map(text, CaseKind::Upper, control)
    }

    /// `casefold`; a C-type collation folds like `asc_tolower`.
    pub(in crate::expr) fn fold(
        self,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, SQLError> {
        self.map(text, CaseKind::Fold, control)
    }

    /// `initcap`: word starts map to titlecase (uppercase under simple mappings) and the rest of each word to lowercase. Words follow ASCII alphanumerics under a C type, Unicode alphanumerics under the builtin provider, and ICU's root word boundaries under ICU.
    pub(in crate::expr) fn titlecase(
        self,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, SQLError> {
        let mut output = ProductionString::new(*control);
        control.check()?;
        crate::expr::text_size::check_allocation_size(text.len() as u128 + 1)?;
        output.reserve(text.len())?;
        let mut mapped = MappedOutput::new(&mut output);
        match self.ctype {
            CollationCtype::Ascii => {
                let mut previous_alphanumeric = false;
                for (start, end) in chunks(text) {
                    control.check()?;
                    for character in text[start..end].chars() {
                        let mapped_character = if previous_alphanumeric {
                            character.to_ascii_lowercase()
                        } else {
                            character.to_ascii_uppercase()
                        };
                        mapped.push(mapped_character)?;
                        previous_alphanumeric = mapped_character.is_ascii_alphanumeric();
                    }
                }
            }
            CollationCtype::UnicodeSimple | CollationCtype::UnicodeFull => {
                let full = self.ctype == CollationCtype::UnicodeFull;
                let characters = UnicodeCharacters::new(FinalSigmaRule::Builtin);
                let mut previous = None;
                for (start, end) in chunks(text) {
                    control.check()?;
                    for (offset, character) in text[start..end].char_indices() {
                        // ASCII letters and digits are alphanumeric under both builtin locales, and their titlecase is their uppercase.
                        let alphanumeric = if character.is_ascii() {
                            character.is_ascii_alphanumeric()
                        } else {
                            characters.is_alphanumeric(character, !full)
                        };
                        let start_of_word = previous != Some(alphanumeric);
                        previous = Some(alphanumeric);
                        if character.is_ascii() {
                            mapped.push(if start_of_word {
                                character.to_ascii_uppercase()
                            } else {
                                character.to_ascii_lowercase()
                            })?;
                            continue;
                        }
                        let kind = match (start_of_word, full) {
                            (false, _) => CaseKind::Lower,
                            (true, true) => CaseKind::Title,
                            (true, false) => CaseKind::Upper,
                        };
                        if full {
                            characters.push_full(
                                text,
                                start + offset,
                                character,
                                kind,
                                &mut mapped,
                                control,
                            )?;
                        } else {
                            mapped.push(characters.simple(character, kind))?;
                        }
                    }
                }
            }
            CollationCtype::Libc { collate, ctype } => {
                let locale = LibcLocale::open(collate, ctype, control)?;
                let mut was_alphanumeric = false;
                for c in text.chars() {
                    control.check()?;
                    let c = locale.map_case(c, !was_alphanumeric);
                    mapped.push(c)?;
                    was_alphanumeric = locale.is_alphanumeric(c);
                }
            }
            CollationCtype::ICURoot => icu_titlecase(text, None, &mut mapped, control)?,
            CollationCtype::ICULocale(locale) => {
                icu_titlecase(text, Some(locale), &mut mapped, control)?;
            }
        }
        mapped.finish()?;
        Ok(output.finish()?)
    }

    fn map(
        self,
        text: &str,
        kind: CaseKind,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, SQLError> {
        let mut output = ProductionString::new(*control);
        control.check()?;
        crate::expr::text_size::check_allocation_size(text.len() as u128 + 1)?;
        output.reserve(text.len())?;
        let mut mapped = MappedOutput::new(&mut output);
        if let CollationCtype::ICULocale(locale) = self.ctype {
            let language = icu_language(locale);
            let case_data = icu_casemap::CaseMapper::new();
            match kind {
                CaseKind::Lower => mapped.write(&case_data.lowercase(text, &language))?,
                CaseKind::Upper => mapped.write(&case_data.uppercase(text, &language))?,
                CaseKind::Fold if matches!(language.language.as_str(), "tr" | "az") => {
                    mapped.write(&case_data.fold_turkic(text))?;
                }
                CaseKind::Fold => mapped.write(&case_data.fold(text))?,
                CaseKind::Title => unreachable!("titlecase selects word boundaries"),
            }
        } else if let CollationCtype::Libc { collate, ctype } = self.ctype {
            let locale = LibcLocale::open(collate, ctype, control)?;
            for c in text.chars() {
                control.check()?;
                mapped.push(locale.map_case(c, kind == CaseKind::Upper))?;
            }
        } else {
            let characters = UnicodeCharacters::new(self.sigma_rule());
            for (start, end) in chunks(text) {
                control.check()?;
                self.map_range(text, start, end, kind, characters, &mut mapped, control)?;
            }
        }
        mapped.finish()?;
        Ok(output.finish()?)
    }

    fn sigma_rule(self) -> FinalSigmaRule {
        if self.ctype == CollationCtype::ICURoot {
            FinalSigmaRule::ICU
        } else {
            FinalSigmaRule::Builtin
        }
    }

    /// Map `text[start..end]`, which begins and ends on character boundaries, alternating ASCII runs, which every provider maps alike, with non-ASCII runs. A context-dependent mapping still reads the whole text.
    #[expect(
        clippy::too_many_arguments,
        reason = "a range of the whole text keeps the context that a capital sigma's lowercase reads"
    )]
    fn map_range(
        self,
        text: &str,
        start: usize,
        end: usize,
        kind: CaseKind,
        characters: UnicodeCharacters,
        mapped: &mut MappedOutput<'_, '_>,
        control: &ProductionControl<'_>,
    ) -> Result<(), ValueRetentionError> {
        let bytes = text.as_bytes();
        let mut position = start;
        while position < end {
            let ascii = bytes[position..end]
                .iter()
                .take_while(|byte| byte.is_ascii())
                .count();
            if ascii > 0 {
                mapped.push_ascii(&text[position..position + ascii], kind == CaseKind::Upper)?;
                position += ascii;
                continue;
            }
            // A non-ASCII character encodes only bytes outside ASCII, so the next ASCII byte starts a character.
            let run_end = bytes[position..end]
                .iter()
                .position(u8::is_ascii)
                .map_or(end, |length| position + length);
            match self.ctype {
                CollationCtype::Ascii => mapped.push_str(&text[position..run_end])?,
                CollationCtype::UnicodeSimple => {
                    for character in text[position..run_end].chars() {
                        mapped.push(characters.simple(character, kind))?;
                    }
                }
                CollationCtype::ICULocale(_) | CollationCtype::Libc { .. } => {
                    unreachable!("locale mapping consumes the whole input")
                }
                CollationCtype::UnicodeFull | CollationCtype::ICURoot => {
                    characters.push_full_run(text, position, run_end, kind, mapped, control)?;
                }
            }
            position = run_end;
        }
        Ok(())
    }
}

fn icu_language(locale: &str) -> icu_locale_core::LanguageIdentifier {
    // ICU selects special casing by primary language. Region, script and Unicode extensions such as en-US-u-va-posix do not change that selection.
    locale
        .split(['-', '_', '.', '@'])
        .next()
        .expect("locale identifier")
        .parse()
        .unwrap_or(icu_locale_core::LanguageIdentifier::UNKNOWN)
}

/// Consecutive ranges of at most [`CHUNK`] bytes that begin and end on character boundaries.
fn chunks(text: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut start = 0;
    std::iter::from_fn(move || {
        (start < text.len()).then(|| {
            let mut end = (start + CHUNK).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let range = (start, end);
            start = end;
            range
        })
    })
}

/// ICU's `ustrcase_internalToTitle` with its default break adjustment: in each word, characters before the first letter, number, symbol, private-use character or cased modifier letter are copied, that character maps to titlecase, and the rest of the word maps to lowercase in the context of the whole string.
fn icu_titlecase(
    text: &str,
    locale: Option<&str>,
    mapped: &mut MappedOutput<'_, '_>,
    control: &ProductionControl<'_>,
) -> Result<(), ValueRetentionError> {
    let characters = UnicodeCharacters::new(FinalSigmaRule::ICU);
    let language = locale.map(icu_language);
    // ICU4C skips uncased modifier letters before the title. Select the start
    // once for all locales and leave language-specific mapping to ICU4X.
    let mut options = icu_casemap::options::TitlecaseOptions::default();
    options.leading_adjustment = Some(icu_casemap::options::LeadingAdjustment::None);
    let icu = CaseMapping {
        ctype: CollationCtype::ICURoot,
    };
    let boundaries = word_breaks::boundaries(text, control)?;
    for (index, segment) in boundaries.windows(2).enumerate() {
        // Words are observed in batches; a long word observes cancellation as its mapped output is admitted.
        if index.is_multiple_of(WORDS) {
            control.check()?;
        }
        let (start, end) = (segment[0], segment[1]);
        let Some((offset, character)) = text[start..end]
            .char_indices()
            .find(|(_, character)| characters.is_title_start(*character))
        else {
            mapped.push_str(&text[start..end])?;
            continue;
        };
        let title = start + offset;
        mapped.push_str(&text[start..title])?;
        if let Some(language) = &language {
            mapped.write(&icu_casemap::TitlecaseMapper::new().titlecase_segment(
                &text[title..end],
                language,
                options,
            ))?;
            continue;
        }
        characters.push_full(text, title, character, CaseKind::Title, mapped, control)?;
        icu.map_range(
            text,
            title + character.len_utf8(),
            end,
            CaseKind::Lower,
            characters,
            mapped,
            control,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
