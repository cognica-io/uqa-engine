//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Interpret ICU locale names against the Unicode release that supplied the SQL collation data.

use super::system::installed_entry_for_locale;
use crate::{SQLError, SQLNotice};
use icu_collator::options::{MaxVariable, Strength};
use icu_collator::preferences::CollationCaseFirst;
use icu_collator::provider::CollationReordering;
use icu_locale_core::{extensions::unicode::key, Locale};
use std::sync::LazyLock;
use uqa_core::memory::{Produced, ProductionControl};

mod reordering;
pub(crate) use reordering::script_first_primary;
mod rule_reader;
mod rule_relations;
mod rule_sources;
pub(crate) use rule_relations::{CollationRule, PositionGroup, ResetPosition};
mod rules;
mod unicode_set;
pub(crate) use unicode_set::RuleSet;
#[cfg(test)]
mod tests;

const VARIABLE_GROUPS: [(&str, MaxVariable); 4] = [
    ("space", MaxVariable::Space),
    ("punct", MaxVariable::Punctuation),
    ("symbol", MaxVariable::Symbol),
    ("currency", MaxVariable::Currency),
];

fn variable_group(name: &str) -> Option<MaxVariable> {
    VARIABLE_GROUPS
        .iter()
        .find_map(|&(word, group)| (word == name).then_some(group))
}

static ALIASES: LazyLock<Vec<(&str, &str, &str)>> = LazyLock::new(|| {
    include_str!("icu76-locale-aliases.tsv")
        .lines()
        .map(|line| {
            let mut fields = line.splitn(3, '\t');
            (
                fields.next().expect("alias class"),
                fields.next().expect("alias"),
                fields.next().expect("canonical spelling"),
            )
        })
        .collect()
});

static TYPES: LazyLock<Vec<(&str, &str)>> = LazyLock::new(|| {
    include_str!("icu76-collation-types.tsv")
        .lines()
        .map(|line| line.split_once('\t').unwrap_or((line, "")))
        .collect()
});

fn alias(kind: &str, value: &str) -> Option<&'static str> {
    let key = value.to_ascii_lowercase().replace('_', "-");
    let index = ALIASES
        .binary_search_by(|(class, original, _)| (*class, *original).cmp(&(kind, key.as_str())))
        .ok()?;
    Some(ALIASES[index].2)
}

fn language_tag(input: &str) -> Option<Locale> {
    let (base, options) = input.split_once('@').map_or((input, ""), |parts| parts);
    let base = base.split('.').next()?.replace('_', "-");
    let base = if base.is_empty() || base.eq_ignore_ascii_case("root") {
        "und"
    } else {
        &base
    };
    let mut tag: Locale = alias("id", base).unwrap_or(base).parse().ok()?;
    if let Some(canonical) = alias("id", tag.id.language.as_str()) {
        let replacement: icu_locale_core::LanguageIdentifier = canonical.parse().ok()?;
        tag.id.language = replacement.language;
        if tag.id.script.is_none() {
            tag.id.script = replacement.script;
        }
        if tag.id.region.is_none() {
            tag.id.region = replacement.region;
        }
    }
    if let Some(region) = tag.id.region {
        if let Some(canonical) = alias("id", &format!("und-{region}")) {
            tag.id.region = canonical
                .parse::<icu_locale_core::LanguageIdentifier>()
                .ok()?
                .region;
        }
    }
    for option in options.split(';').filter(|option| !option.is_empty()) {
        let (name, value) = option.split_once('=')?;
        let name = name.trim().to_ascii_lowercase();
        let key_name = alias("key", &name).unwrap_or(name.as_str());
        let value = value.trim().to_ascii_lowercase();
        let value = alias(key_name, &value).unwrap_or(value.as_str());
        if key_name.len() == 1 {
            tag = format!("{tag}-{key_name}-{value}").parse().ok()?;
        } else {
            tag.extensions
                .unicode
                .keywords
                .set(key_name.parse().ok()?, value.parse().ok()?);
        }
    }
    Some(tag)
}

const VALIDATION_HINT: &str =
    "To disable ICU locale validation, set the parameter \"icu_validation_level\" to \"disabled\".";

fn invalid(locale: &str) -> SQLError {
    collator_error(locale, None, "U_ILLEGAL_ARGUMENT_ERROR")
}

pub(crate) fn collator_error(locale: &str, rules: Option<&str>, reason: &str) -> SQLError {
    let message = match rules {
        Some(rules) => format!(
            "could not open collator for locale \"{locale}\" with rules \"{rules}\": {reason}"
        ),
        None => format!("could not open collator for locale \"{locale}\": {reason}"),
    };
    SQLError::Routine {
        sqlstate: "22023".into(),
        message,
    }
}

pub(super) fn standard_form(
    original: &str,
    notice: &mut dyn FnMut(SQLNotice),
    control: &ProductionControl<'_>,
) -> Result<String, SQLError> {
    control.check()?;
    let tag = language_tag(original);
    let locale = if let Some(tag) = &tag {
        let canonical = tag.to_string();
        if canonical != original {
            notice(SQLNotice::notice(format!(
                "using standard form \"{canonical}\" for ICU locale \"{original}\""
            )));
        }
        canonical
    } else {
        notice(SQLNotice::warning(format!("could not convert locale name \"{original}\" to language tag: U_ILLEGAL_ARGUMENT_ERROR")).with_sqlstate("22023"));
        original.to_owned()
    };
    let language = tag
        .as_ref()
        .map_or_else(|| raw_language(original), |tag| tag.id.language.as_str());
    if !language.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        notice(
            SQLNotice::warning(format!(
                "could not get language from ICU locale \"{locale}\": U_ILLEGAL_ARGUMENT_ERROR"
            ))
            .with_sqlstate("22023")
            .with_hint(VALIDATION_HINT),
        );
        return Err(invalid(&locale));
    }
    let language = language.to_ascii_lowercase();
    if !language.is_empty() && language != "und" && installed_entry_for_locale(&language).is_none()
    {
        notice(
            SQLNotice::warning(format!(
                "ICU locale \"{locale}\" has unknown language \"{language}\""
            ))
            .with_sqlstate("22023")
            .with_hint(VALIDATION_HINT),
        );
    }
    if let Some(tag) = tag.as_ref() {
        resolve(&locale, Some(tag), control)?;
    }
    Ok(locale)
}

fn raw_language(locale: &str) -> &str {
    locale.split(['-', '_', '.', '@']).next().unwrap_or("")
}

fn ancestors(mut name: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if name.is_empty() {
            return None;
        }
        let current = name;
        name = match current.rsplit_once('-') {
            Some((parent, _)) => parent,
            None if current != "und" => "und",
            None => "",
        };
        Some(current)
    })
}

fn locale_data(locale: &str, parsed: Option<&Locale>) -> (ICUOrdering, &'static str) {
    let base = parsed.map_or_else(
        || raw_language(locale).to_ascii_lowercase(),
        |tag| {
            if tag
                .extensions
                .unicode
                .keywords
                .get(&key!("va"))
                .is_some_and(|value| value.to_string() == "posix")
            {
                format!("{}-u-va-posix", tag.id)
            } else {
                tag.id.to_string()
            }
        },
    );
    if let Some(tag) = parsed {
        if let Some(kind) = tag.extensions.unicode.keywords.get(&key!("co")) {
            let kind = kind.to_string();
            if let Some(options) = ancestors(&base).find_map(|id| {
                TYPES
                    .binary_search_by_key(&id, |(name, _)| *name)
                    .ok()
                    .map(|index| TYPES[index].1)
            }) {
                if let Some((selected, version)) = options
                    .split('\t')
                    .filter_map(|pair| pair.split_once('='))
                    .find_map(|(key, selected)| {
                        (key == kind).then(|| selected.rsplit_once(':')).flatten()
                    })
                {
                    let resource = super::installed_icu_sort_locale(selected).unwrap_or(selected);
                    return (ICUOrdering::for_resource(resource, selected), version);
                }
            }
        }
    }
    let selected = ancestors(&base).find_map(|name| {
        Some((
            ICUOrdering::for_resource(super::installed_icu_sort_locale(name)?, name),
            installed_entry_for_locale(name)?.actual_version?,
        ))
    });
    selected.unwrap_or_else(|| {
        (
            ICUOrdering::for_resource("und", "und"),
            super::ICU_ROOT_VERSION,
        )
    })
}

/// ICU versions the locale's collator independently of SQL-supplied rules and the recorded version.
pub(super) fn version(
    locale: &str,
    control: &ProductionControl<'_>,
) -> Result<&'static str, SQLError> {
    Ok(resolve(locale, language_tag(locale).as_ref(), control)?.1)
}

/// Overrides on the locale's own ICU ordering. Absent attributes retain the data provider's setting.
pub(crate) struct ICUOrdering {
    pub data_locale: &'static str,
    pub base_rules: &'static str,
    pub reordering: Option<Produced<CollationReordering<'static>>>,
    pub strength: Option<Strength>,
    pub case_level: Option<bool>,
    pub case_first: Option<CollationCaseFirst>,
    pub backwards: Option<bool>,
    pub normalization: Option<bool>,
    pub alternate_shifted: Option<bool>,
    pub max_variable: Option<MaxVariable>,
    pub numeric: Option<bool>,
}

impl ICUOrdering {
    /// The base rule sequence runs against root before the SQL declaration's own settings.
    pub(crate) fn inherit_rule_settings(&mut self, base: Self) {
        self.data_locale = base.data_locale;
        self.reordering = self.reordering.take().or(base.reordering);
        self.case_first = self.case_first.or(base.case_first);
        self.case_level = self.case_level.or(base.case_level);
        self.backwards = self.backwards.or(base.backwards);
        self.normalization = self.normalization.or(base.normalization);
        self.alternate_shifted = self.alternate_shifted.or(base.alternate_shifted);
        self.max_variable = self.max_variable.or(base.max_variable);
        self.numeric = self.numeric.or(base.numeric);
    }

    pub(crate) fn for_resource(data_locale: &'static str, locale: &str) -> Self {
        Self {
            data_locale,
            base_rules: rule_sources::base_rules(locale),
            reordering: None,
            strength: None,
            case_level: None,
            case_first: None,
            backwards: None,
            normalization: None,
            alternate_shifted: None,
            max_variable: None,
            numeric: None,
        }
    }

    fn apply_keywords(
        &mut self,
        locale: &str,
        tag: &Locale,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        for (key, value) in tag.extensions.unicode.keywords.iter() {
            if *key == key!("kr") {
                self.reordering = Some(reordering::locale_order(locale, value, control)?);
                continue;
            }
            let scalar = value.as_single_subtag().map(|subtag| subtag.as_str());
            let boolean = || match scalar {
                None if value.is_empty() => Ok(true),
                Some("true") => Ok(true),
                Some("false") => Ok(false),
                _ => Err(invalid(locale)),
            };
            match key.as_str() {
                "ks" => {
                    self.strength = Some(match scalar.unwrap_or("") {
                        "level1" => Strength::Primary,
                        "level2" => Strength::Secondary,
                        "level3" => Strength::Tertiary,
                        "level4" => Strength::Quaternary,
                        "identic" => Strength::Identical,
                        _ => return Err(invalid(locale)),
                    });
                }
                "kf" => {
                    self.case_first = Some(match scalar.unwrap_or("") {
                        "upper" => CollationCaseFirst::Upper,
                        "lower" => CollationCaseFirst::Lower,
                        "false" => CollationCaseFirst::False,
                        _ => return Err(invalid(locale)),
                    });
                }
                "kc" => self.case_level = Some(boolean()?),
                "kb" => self.backwards = Some(boolean()?),
                "kk" => self.normalization = Some(boolean()?),
                "kn" => self.numeric = Some(boolean()?),
                "ka" => {
                    self.alternate_shifted = Some(match scalar {
                        Some("shifted") => true,
                        Some("noignore") => false,
                        _ => return Err(invalid(locale)),
                    });
                }
                "kv" => {
                    self.max_variable = Some(
                        scalar
                            .and_then(variable_group)
                            .ok_or_else(|| invalid(locale))?,
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn resolve(
    locale: &str,
    parsed: Option<&Locale>,
    control: &ProductionControl<'_>,
) -> Result<(ICUOrdering, &'static str), SQLError> {
    let (mut settings, version) = locale_data(locale, parsed);
    if let Some(tag) = parsed {
        settings.apply_keywords(locale, tag, control)?;
    }
    Ok((settings, version))
}

pub(crate) fn declared_ordering(
    locale: &str,
    control: &ProductionControl<'_>,
) -> Result<ICUOrdering, SQLError> {
    if let Some(resource) = super::installed_icu_sort_locale(locale) {
        return Ok(ICUOrdering::for_resource(resource, locale));
    }
    let (settings, _) = resolve(locale, language_tag(locale).as_ref(), control)?;
    Ok(settings)
}
