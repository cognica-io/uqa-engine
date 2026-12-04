//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read ICU rule settings using the rule grammar, whose attribute names differ from BCP 47 keys.

use super::rule_reader::{words, RuleReader};
use super::rule_relations::CollationRule;
use super::{
    collator_error, reordering, variable_group, CollationCaseFirst, ICUOrdering, ProductionControl,
    SQLError,
};

impl ICUOrdering {
    pub(crate) fn read_rules(
        &mut self,
        locale: &str,
        rules: &str,
        source: &str,
        control: &ProductionControl<'_>,
        mut emit: impl FnMut(CollationRule<'_>, &Self) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let invalid = || collator_error(locale, Some(rules), "U_INVALID_FORMAT_ERROR");
        let mut inputs = uqa_core::memory::ProductionSmallVec::<[&str; 4]>::new(*control);
        let mut reader = RuleReader {
            locale,
            rules,
            rest: source,
            control: *control,
        };
        loop {
            control.check()?;
            reader.skip_comments()?;
            if reader.rest.is_empty() {
                if let Some(next) = inputs.pop() {
                    reader.rest = next;
                    continue;
                }
                return Ok(());
            }
            if reader.consume('&') {
                reader.chain(&mut |rule| emit(rule, self))?;
                continue;
            }
            if reader.consume('@') {
                self.backwards = Some(true);
                continue;
            }
            if reader.consume('!') {
                continue; // ICU retains the historical Thai/Lao modifier as a no-op.
            }
            if !reader.consume('[') {
                return Err(invalid());
            }
            let (setting, has_set) = reader.setting_prefix()?;
            let mut words = words(setting);
            let name = words.next().ok_or_else(invalid)?;
            if has_set {
                let set = reader.rule_set()?;
                if words.next().is_some() {
                    return Err(invalid());
                }
                match name {
                    "optimize" => {}
                    "suppressContractions" => {
                        emit(CollationRule::SuppressContractions(&set), self)?;
                    }
                    _ => return Err(invalid()),
                }
                continue;
            }
            if name == "reorder" {
                self.reordering = Some(reordering::compile(locale, Some(rules), words, control)?);
                continue;
            }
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
                    self.max_variable = Some(variable_group(value).ok_or_else(invalid)?);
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
                "hiraganaQ" if value == "off" => {}
                "import" => {
                    let tag = value
                        .parse::<icu_locale_core::Locale>()
                        .map_err(|_| invalid())?;
                    let imported = super::rule_sources::imported(&tag).ok_or_else(|| {
                        collator_error(locale, Some(rules), "U_MISSING_RESOURCE_ERROR")
                    })?;
                    inputs.push(reader.rest)?;
                    reader.rest = imported;
                }
                _ => return Err(invalid()),
            }
        }
    }
}
