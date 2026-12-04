//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read ICU rule settings using the rule grammar, whose attribute names differ from BCP 47 keys.

use super::{CollationCaseFirst, ICUOrdering, MaxVariable, ProductionControl, SQLError, Strength};
use icu_properties::{props::PatternWhiteSpace, CodePointSetData};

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
        let blanks = CodePointSetData::new::<PatternWhiteSpace>();
        let mut input = rules;
        while !input.is_empty() {
            control.check()?;
            let mut characters = input.chars();
            let ch = characters.next().expect("nonempty rule");
            input = characters.as_str();
            match ch {
                '@' => {
                    self.backwards = Some(true);
                    continue;
                }
                '!' => continue, // ICU retains this historical Thai/Lao modifier as a no-op.
                ch if blanks.contains(ch) => continue,
                '#' => {
                    for ch in characters.by_ref() {
                        control.check()?;
                        if matches!(
                            ch,
                            '\r' | '\n' | '\u{000c}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
                        ) {
                            break;
                        }
                    }
                    input = characters.as_str();
                    continue;
                }
                '[' => {}
                _ => return Err(invalid()),
            }
            let setting = input;
            let mut end = None;
            for (index, ch) in setting.char_indices() {
                control.check()?;
                if ch == ']' {
                    end = Some(index);
                    break;
                }
            }
            let end = end.ok_or_else(invalid)?;
            let mut words = setting[..end]
                .split(|ch| blanks.contains(ch))
                .filter(|word| !word.is_empty());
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
