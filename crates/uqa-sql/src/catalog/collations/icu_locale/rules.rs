//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read ICU rule settings using the rule grammar, whose attribute names differ from BCP 47 keys.

use super::{CollationCaseFirst, ICUOrdering, MaxVariable, ProductionControl, SQLError, Strength};

impl ICUOrdering {
    pub(crate) fn apply_rules(
        &mut self,
        locale: &str,
        rules: &str,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        // PostgreSQL passes the locale's base rules and the supplied rules to ucol_openRules.
        // Its explicit UCOL_DEFAULT_STRENGTH argument selects tertiary after parsing.
        *self = Self::for_resource(self.data_locale);
        self.strength = Some(Strength::Tertiary);
        let invalid = || {
            SQLError::Routine {
            sqlstate: "22023".into(),
            message: format!("could not open collator for locale \"{locale}\" with rules \"{rules}\": U_INVALID_FORMAT_ERROR"),
        }
        };
        let mut input = rules;
        while !input.is_empty() {
            control.check()?;
            let ch = input.chars().next().expect("nonempty rule");
            if ch.is_whitespace() {
                input = &input[ch.len_utf8()..];
                continue;
            }
            if let Some(comment) = input.strip_prefix('#') {
                let mut tail = comment.char_indices();
                for (_, ch) in tail.by_ref() {
                    control.check()?;
                    if matches!(
                        ch,
                        '\r' | '\n' | '\u{000c}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
                    ) {
                        break;
                    }
                }
                input = tail.as_str();
                continue;
            }
            let Some(setting) = input.strip_prefix('[') else {
                return Err(invalid());
            };
            let mut end = None;
            for (index, ch) in setting.char_indices() {
                control.check()?;
                if ch == ']' {
                    end = Some(index);
                    break;
                }
            }
            let end = end.ok_or_else(invalid)?;
            let mut words = setting[..end].split_whitespace();
            let name = words.next().ok_or_else(invalid)?;
            let value = words.next().ok_or_else(invalid)?;
            if words.next().is_some() {
                return Err(invalid());
            }
            let on = || match value {
                "on" => Ok(true),
                "off" => Ok(false),
                _ => Err(invalid()),
            };
            match name {
                "strength" if matches!(value, "1" | "2" | "3" | "4" | "I") => {}
                "alternate" => {
                    self.alternate_shifted = Some(match value {
                        "shifted" => true,
                        "non-ignorable" => false,
                        _ => return Err(invalid()),
                    });
                }
                "maxVariable" => {
                    self.max_variable = Some(match value {
                        "space" => MaxVariable::Space,
                        "punct" => MaxVariable::Punctuation,
                        "symbol" => MaxVariable::Symbol,
                        "currency" => MaxVariable::Currency,
                        _ => return Err(invalid()),
                    });
                }
                "caseFirst" => {
                    self.case_first = Some(match value {
                        "off" => CollationCaseFirst::False,
                        "lower" => CollationCaseFirst::Lower,
                        "upper" => CollationCaseFirst::Upper,
                        _ => return Err(invalid()),
                    });
                }
                "caseLevel" => self.case_level = Some(on()?),
                "normalization" => self.normalization = Some(on()?),
                "numericOrdering" => self.numeric = Some(on()?),
                "backwards" if value == "2" => self.backwards = Some(true),
                _ => return Err(invalid()),
            }
            input = &setting[end + 1..];
        }
        Ok(())
    }
}
