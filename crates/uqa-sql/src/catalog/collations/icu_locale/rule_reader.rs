//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! ICU collation rule tokens. All offsets are UTF-8 boundaries in the original declaration.

use super::{collator_error, ProductionControl, SQLError};
use icu_properties::{props::PatternWhiteSpace, CodePointSetData};
use uqa_core::memory::{Produced, ProductionString};

pub(super) struct RuleReader<'text, 'control> {
    pub locale: &'text str,
    pub rules: &'text str,
    pub rest: &'text str,
    pub control: ProductionControl<'control>,
}

impl<'text> RuleReader<'text, '_> {
    pub fn invalid(&self) -> SQLError {
        collator_error(self.locale, Some(self.rules), "U_INVALID_FORMAT_ERROR")
    }

    pub fn consume(&mut self, token: char) -> bool {
        if let Some(rest) = self.rest.strip_prefix(token) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    pub(super) fn advance(&mut self) -> Result<Option<char>, SQLError> {
        self.control.check()?;
        let mut chars = self.rest.chars();
        let next = chars.next();
        self.rest = chars.as_str();
        Ok(next)
    }

    pub fn whitespace(&mut self) -> Result<(), SQLError> {
        let blanks = CodePointSetData::new::<PatternWhiteSpace>();
        while self.rest.starts_with(|ch| blanks.contains(ch)) {
            self.advance()?;
        }
        Ok(())
    }

    /// A comment separates commands and relations. Within an operand only quoting or escaping makes a hash literal.
    pub fn skip_comments(&mut self) -> Result<(), SQLError> {
        self.whitespace()?;
        while self.consume('#') {
            while let Some(ch) = self.advance()? {
                if matches!(
                    ch,
                    '\r' | '\n' | '\u{000c}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
                ) {
                    break;
                }
            }
            self.whitespace()?;
        }
        Ok(())
    }

    /// Read the words between an opening bracket and its closing bracket.
    pub fn setting(&mut self) -> Result<&'text str, SQLError> {
        let (words, has_set) = self.setting_prefix()?;
        if has_set {
            return Err(self.invalid());
        }
        Ok(words)
    }

    /// A nested opening bracket terminates the option name and starts its set operand.
    pub(super) fn setting_prefix(&mut self) -> Result<(&'text str, bool), SQLError> {
        let start = self.rest;
        loop {
            let rest = self.rest;
            let ch = self.advance()?.ok_or_else(|| self.invalid())?;
            match ch {
                ']' => return Ok((&start[..start.len() - rest.len()], false)),
                '[' => {
                    self.rest = rest;
                    return Ok((&start[..start.len() - rest.len()], true));
                }
                '-' | '_' => {}
                ch if ch.is_ascii_punctuation() => return Err(self.invalid()),
                _ => {}
            }
        }
    }

    /// Decode ICU's doubled apostrophe and single-scalar backslash escape. Unquoted ASCII punctuation delimits a string.
    pub fn literal(&mut self) -> Result<Produced<String>, SQLError> {
        let mut text = ProductionString::new(self.control);
        let blanks = CodePointSetData::new::<PatternWhiteSpace>();
        let mut quoted = false;
        while let Some(ch) = self.rest.chars().next() {
            self.control.check()?;
            if self.consume('\'') {
                if self.consume('\'') {
                    text.push('\'')?;
                } else {
                    quoted = !quoted;
                }
                continue;
            }
            let scalar = if !quoted && self.consume('\\') {
                self.advance()?.ok_or_else(|| self.invalid())?
            } else {
                if !quoted && (ch.is_ascii_punctuation() || blanks.contains(ch)) {
                    break;
                }
                self.advance()?.expect("peeked scalar")
            };
            if ('\u{fffd}'..='\u{ffff}').contains(&scalar) {
                return Err(self.invalid());
            }
            text.push(scalar)?;
        }
        if quoted || text.is_empty() {
            return Err(self.invalid());
        }
        Ok(text.finish()?)
    }
}

pub(super) fn words(setting: &str) -> impl Iterator<Item = &str> {
    let blanks = CodePointSetData::new::<PatternWhiteSpace>();
    setting
        .split(move |ch| blanks.contains(ch))
        .filter(|value| !value.is_empty())
}
