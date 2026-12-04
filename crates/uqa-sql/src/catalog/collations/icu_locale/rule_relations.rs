//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read LDML reset positions and relation operands in declaration order.

use super::rule_reader::{words, RuleReader};
use super::{SQLError, Strength};
use icu_properties::{props::NfdInert, CodePointSetData};
use uqa_core::memory::Produced;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PositionGroup {
    TertiaryIgnorable,
    SecondaryIgnorable,
    PrimaryIgnorable,
    Variable,
    Regular,
    Implicit,
    Trailing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetPosition<'a> {
    Text(&'a str),
    First(PositionGroup),
    Last(PositionGroup),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CollationRule<'a> {
    SuppressContractions(&'a super::RuleSet),
    Reset {
        before: Option<Strength>,
        position: ResetPosition<'a>,
    },
    Relation {
        strength: Strength,
        prefix: &'a str,
        text: &'a str,
        extension: &'a str,
    },
}

fn position(name: &str) -> Option<ResetPosition<'_>> {
    let mut words = words(name);
    let first = words.next()?;
    let group = match (first, words.next(), words.next()) {
        ("top", None, None) => return Some(ResetPosition::Last(PositionGroup::Regular)),
        ("variable", Some("top"), None) => {
            return Some(ResetPosition::Last(PositionGroup::Variable))
        }
        (_, Some("tertiary"), Some("ignorable")) => PositionGroup::TertiaryIgnorable,
        (_, Some("secondary"), Some("ignorable")) => PositionGroup::SecondaryIgnorable,
        (_, Some("primary"), Some("ignorable")) => PositionGroup::PrimaryIgnorable,
        (_, Some("variable"), None) => PositionGroup::Variable,
        (_, Some("regular"), None) => PositionGroup::Regular,
        (_, Some("implicit"), None) => PositionGroup::Implicit,
        (_, Some("trailing"), None) => PositionGroup::Trailing,
        _ => return None,
    };
    if words.next().is_some() {
        return None;
    }
    match first {
        "first" => Some(ResetPosition::First(group)),
        "last" => Some(ResetPosition::Last(group)),
        _ => None,
    }
}

impl RuleReader<'_, '_> {
    fn operand(&mut self) -> Result<Produced<String>, SQLError> {
        self.whitespace()?;
        let text = self.literal()?;
        self.whitespace()?;
        Ok(text)
    }

    pub fn chain(
        &mut self,
        emit: &mut impl FnMut(CollationRule<'_>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.whitespace()?;
        let before = if let Some(rest) = self.rest.strip_prefix("[before") {
            self.rest = rest;
            self.whitespace()?;
            if self.rest.len() == rest.len() {
                return Err(self.invalid());
            }
            let strength = if self.consume('1') {
                Strength::Primary
            } else if self.consume('2') {
                Strength::Secondary
            } else if self.consume('3') {
                Strength::Tertiary
            } else {
                return Err(self.invalid());
            };
            if !self.consume(']') {
                return Err(self.invalid());
            }
            self.whitespace()?;
            Some(strength)
        } else {
            None
        };
        let text;
        let reset = if self.consume('[') {
            position(self.setting()?).ok_or_else(|| self.invalid())?
        } else {
            text = self.operand()?;
            ResetPosition::Text(&text)
        };
        emit(CollationRule::Reset {
            before,
            position: reset,
        })?;
        let mut first = true;
        loop {
            self.skip_comments()?;
            let Some((strength, starred)) = self.operator() else {
                return if first { Err(self.invalid()) } else { Ok(()) };
            };
            if before.is_some_and(|bound| strength < bound || (first && strength != bound)) {
                return Err(self.invalid());
            }
            if starred {
                self.starred(strength, emit)?;
            } else {
                let initial = self.operand()?;
                let after_bar;
                let (prefix, text) = if self.consume('|') {
                    after_bar = self.operand()?;
                    if ![initial.as_str(), after_bar.as_str()].into_iter().all(|s| {
                        crate::expr::nfc_boundary_before(
                            s.chars().next().expect("nonempty operand"),
                        )
                    }) {
                        return Err(self.invalid());
                    }
                    (initial.as_str(), after_bar.as_str())
                } else {
                    ("", initial.as_str())
                };
                let extension = self.consume('/').then(|| self.operand()).transpose()?;
                emit(CollationRule::Relation {
                    strength,
                    prefix,
                    text,
                    extension: extension.as_deref().map_or("", String::as_str),
                })?;
            }
            first = false;
        }
    }

    fn operator(&mut self) -> Option<(Strength, bool)> {
        if self.consume(';') {
            return Some((Strength::Secondary, false));
        }
        if self.consume(',') {
            return Some((Strength::Tertiary, false));
        }
        let strength = if self.consume('=') {
            Strength::Identical
        } else if self.consume('<') {
            let mut level = Strength::Primary;
            for next in [
                Strength::Secondary,
                Strength::Tertiary,
                Strength::Quaternary,
            ] {
                if !self.consume('<') {
                    break;
                }
                level = next;
            }
            level
        } else {
            return None;
        };
        Some((strength, self.consume('*')))
    }

    fn starred(
        &mut self,
        strength: Strength,
        emit: &mut impl FnMut(CollationRule<'_>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.whitespace()?;
        let inert = CodePointSetData::new::<NfdInert>();
        let mut previous = None;
        let mut range = false;
        loop {
            let raw = self.literal()?;
            let mut chars = raw.chars();
            if range {
                let start: char = previous.take().ok_or_else(|| self.invalid())?;
                let end = chars.next().expect("nonempty operand");
                if start > end {
                    return Err(self.invalid());
                }
                for scalar in (u32::from(start) + 1)..=u32::from(end) {
                    self.control.check()?;
                    let ch = char::from_u32(scalar).ok_or_else(|| self.invalid())?;
                    if !inert.contains(ch) || ('\u{fffd}'..='\u{ffff}').contains(&ch) {
                        return Err(self.invalid());
                    }
                    emit(CollationRule::Relation {
                        strength,
                        prefix: "",
                        text: ch.encode_utf8(&mut [0; 4]),
                        extension: "",
                    })?;
                }
            }
            for ch in chars {
                self.control.check()?;
                if !inert.contains(ch) {
                    return Err(self.invalid());
                }
                emit(CollationRule::Relation {
                    strength,
                    prefix: "",
                    text: ch.encode_utf8(&mut [0; 4]),
                    extension: "",
                })?;
                previous = Some(ch);
            }
            if !self.consume('-') {
                return Ok(());
            }
            range = true;
        }
    }
}
