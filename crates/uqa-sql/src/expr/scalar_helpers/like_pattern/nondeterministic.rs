//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL`'s UTF-8 LIKE matcher partitions a nondeterministic pattern at wildcards. A literal can compare equal to several prefixes of different byte lengths.

use super::{dangling_escape, ProductionControl, Result};
use crate::catalog::collations::{CollationDefinition, StringComparison};
use uqa_core::memory::{Produced, ProductionSmallVec, ProductionString};

pub(super) fn matches(
    input: &str,
    pattern: &str,
    escape: Option<char>,
    definition: CollationDefinition<&str>,
    control: &ProductionControl<'_>,
) -> Result<bool> {
    let comparison = definition.comparison(true, control)?;
    let normalized = if escape == Some('\\') {
        None
    } else {
        Some(crate::expr::pattern::normalize_escape(
            pattern, escape, control,
        )?)
    };
    let pattern = normalized.as_deref().map_or(pattern, String::as_str);
    let mut text = input.as_bytes();
    let mut pattern = pattern.as_bytes();
    let mut alternatives = ProductionSmallVec::<[Alternatives<'_>; 4]>::new(*control);
    loop {
        let mut outcome =
            match_until_choice(text, pattern, &comparison, &mut alternatives, control)?;
        if outcome == Outcome::Matched {
            return Ok(true);
        }
        loop {
            let Some(frame) = alternatives.last_mut() else {
                return Ok(false);
            };
            if let Some((next_text, next_pattern)) = frame.next(outcome, &comparison, control)? {
                (text, pattern) = (next_text, next_pattern);
                break;
            }
            outcome = match frame {
                Alternatives::Percent { .. } => Outcome::EndOfText,
                Alternatives::Literal { .. } => Outcome::Mismatch,
            };
            alternatives.pop();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Matched,
    Mismatch,
    EndOfText,
}

type Stack<'a, 'c> = ProductionSmallVec<'c, [Alternatives<'a>; 4]>;

fn after_character(text: &[u8]) -> &[u8] {
    let mut i = 1;
    while i < text.len() && text[i] & 0xc0 == 0x80 {
        i += 1;
    }
    &text[i..]
}

fn match_until_choice<'a>(
    mut text: &'a [u8],
    mut pattern: &'a [u8],
    comparison: &StringComparison,
    alternatives: &mut Stack<'a, '_>,
    control: &ProductionControl<'_>,
) -> Result<Outcome> {
    while !text.is_empty() && !pattern.is_empty() {
        control.check()?;
        match pattern[0] {
            b'\\' => {
                let Some((&escaped, rest)) = pattern[1..].split_first() else {
                    return Err(dangling_escape());
                };
                // PostgreSQL matches the escaped leading byte literally before resuming collation-aware comparison.
                if escaped != text[0] {
                    return Ok(Outcome::Mismatch);
                }
                pattern = rest;
                text = &text[1..];
            }
            b'_' => {
                pattern = &pattern[1..];
                text = after_character(text);
            }
            b'%' => {
                pattern = &pattern[1..];
                while let Some((&wildcard @ (b'_' | b'%'), rest)) = pattern.split_first() {
                    control.check()?;
                    if wildcard == b'_' {
                        if text.is_empty() {
                            return Ok(Outcome::EndOfText);
                        }
                        text = after_character(text);
                    }
                    pattern = rest;
                }
                if pattern.is_empty() {
                    return Ok(Outcome::Matched);
                }
                if pattern == b"\\" {
                    return Err(dangling_escape());
                }
                alternatives.push(Alternatives::Percent { text, pattern })?;
                return Ok(Outcome::Mismatch);
            }
            _ => {
                let (literal, rest) = literal_fragment(pattern, control)?;
                if rest.is_empty() {
                    let text = Comparable::new(text, false, control)?;
                    let equal = comparison
                        .compare(literal.text(), text.text(), control)?
                        .is_eq();
                    return Ok(if equal {
                        Outcome::Matched
                    } else {
                        Outcome::Mismatch
                    });
                }
                alternatives.push(Alternatives::Literal {
                    literal,
                    text,
                    pattern: rest,
                    end: Some(0),
                })?;
                return Ok(Outcome::Mismatch);
            }
        }
    }
    if !text.is_empty() {
        return Ok(Outcome::Mismatch);
    }
    for &c in pattern {
        control.check()?;
        if c != b'%' {
            return Ok(Outcome::EndOfText);
        }
    }
    Ok(Outcome::Matched)
}

enum Alternatives<'a> {
    Percent {
        text: &'a [u8],
        pattern: &'a [u8],
    },
    Literal {
        literal: Comparable<'a>,
        text: &'a [u8],
        pattern: &'a [u8],
        end: Option<usize>,
    },
}

impl<'a> Alternatives<'a> {
    fn next(
        &mut self,
        outcome: Outcome,
        comparison: &StringComparison,
        control: &ProductionControl<'_>,
    ) -> Result<Option<(&'a [u8], &'a [u8])>> {
        match self {
            Self::Percent { text, pattern } => {
                if outcome == Outcome::EndOfText || text.is_empty() {
                    return Ok(None);
                }
                let remaining = *text;
                *text = after_character(remaining);
                Ok(Some((remaining, pattern)))
            }
            Self::Literal {
                literal,
                text,
                pattern,
                end,
            } => {
                while let Some(n) = *end {
                    control.check()?;
                    let remaining = &text[n..];
                    *end = (!remaining.is_empty())
                        .then(|| text.len() - after_character(remaining).len());
                    let candidate = Comparable::new(&text[..n], false, control)?;
                    if comparison
                        .compare(literal.text(), candidate.text(), control)?
                        .is_eq()
                    {
                        return Ok(Some((remaining, pattern)));
                    }
                }
                Ok(None)
            }
        }
    }
}

fn literal_fragment<'a>(
    pattern: &'a [u8],
    control: &ProductionControl<'_>,
) -> Result<(Comparable<'a>, &'a [u8])> {
    let mut end = 0;
    let mut escaped = false;
    while let Some(&byte) = pattern.get(end) {
        control.check()?;
        match byte {
            b'%' | b'_' => break,
            b'\\' => {
                escaped = true;
                end += 1;
                if end == pattern.len() {
                    return Err(dangling_escape());
                }
            }
            _ => {}
        }
        end += 1;
    }
    Ok((
        Comparable::new(&pattern[..end], escaped, control)?,
        &pattern[end..],
    ))
}

enum Comparable<'a> {
    Borrowed(&'a str),
    Owned(Produced<String>),
}

impl<'a> Comparable<'a> {
    fn new(bytes: &'a [u8], unescape: bool, control: &ProductionControl<'_>) -> Result<Self> {
        if !unescape {
            if let Ok(text) = std::str::from_utf8(bytes) {
                return Ok(Self::Borrowed(text));
            }
        }
        let mut output = ProductionString::new(*control);
        // A literal escape may have consumed just the leading byte of a character. ICU interprets each malformed subsequence in the remaining slice as U+FFFD.
        for chunk in bytes.utf8_chunks() {
            if unescape {
                for part in chunk.valid().split('\\') {
                    output.push_str(part)?;
                }
            } else {
                output.push_str(chunk.valid())?;
            }
            if !chunk.invalid().is_empty() {
                output.push('\u{fffd}')?;
            }
        }
        Ok(Self::Owned(output.finish()?))
    }

    fn text(&self) -> &str {
        match self {
            Self::Borrowed(value) => value,
            Self::Owned(value) => value,
        }
    }
}
