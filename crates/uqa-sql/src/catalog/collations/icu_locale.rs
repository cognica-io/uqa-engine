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
use icu_locale_core::{extensions::unicode::key, Locale};
use std::sync::LazyLock;
use uqa_core::memory::ProductionControl;

mod rules;
#[cfg(test)]
mod tests;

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
    SQLError::Routine {
        sqlstate: "22023".into(),
        message: format!(
            "could not open collator for locale \"{locale}\": U_ILLEGAL_ARGUMENT_ERROR"
        ),
    }
}

pub(super) fn standard_form(
    original: &str,
    notice: &mut dyn FnMut(SQLNotice),
    control: &ProductionControl<'_>,
) -> Result<String, SQLError> {
    control.check()?;
    let tag = language_tag(original);
    let locale = match &tag {
        Some(tag) => {
            let canonical = tag.to_string();
            if canonical != original {
                notice(SQLNotice::notice(format!(
                    "using standard form \"{canonical}\" for ICU locale \"{original}\""
                )));
            }
            canonical
        }
        None => {
            notice(SQLNotice::warning(format!("could not convert locale name \"{original}\" to language tag: U_ILLEGAL_ARGUMENT_ERROR")).with_sqlstate("22023"));
            original.to_owned()
        }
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
        validate_settings(tag, &locale)?;
    }
    Ok(locale)
}

fn raw_language(locale: &str) -> &str {
    locale.split(['-', '_', '.', '@']).next().unwrap_or("")
}

fn validate_settings(tag: &Locale, display: &str) -> Result<(), SQLError> {
    for (key, value) in tag.extensions.unicode.keywords.iter() {
        let value = value.to_string();
        let valid = match key.as_str() {
            "ks" => matches!(
                value.as_str(),
                "level1" | "level2" | "level3" | "level4" | "identic"
            ),
            "ka" => matches!(value.as_str(), "noignore" | "shifted"),
            "kf" => matches!(value.as_str(), "upper" | "lower" | "false"),
            "kb" | "kc" | "kk" | "kn" => matches!(value.as_str(), "" | "true" | "false"),
            "kv" => matches!(value.as_str(), "space" | "punct" | "symbol" | "currency"),
            _ => true,
        };
        if !valid {
            return Err(invalid(display));
        }
    }
    Ok(())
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

fn locale_data(
    locale: &str,
    parsed: Option<&Locale>,
) -> Result<(&'static str, &'static str), SQLError> {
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
        validate_settings(tag, locale)?;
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
                    return Ok((resource, version));
                }
            }
        }
    }
    let selected = ancestors(&base).find_map(|name| {
        Some((
            super::installed_icu_sort_locale(name)?,
            installed_entry_for_locale(name)?.actual_version?,
        ))
    });
    Ok(selected.unwrap_or(("und", super::ICU_ROOT_VERSION)))
}

/// ICU versions the locale's collator independently of SQL-supplied rules and the recorded version.
pub(super) fn version(locale: &str) -> Result<&'static str, SQLError> {
    Ok(locale_data(locale, language_tag(locale).as_ref())?.1)
}

/// Overrides on the locale's own ICU ordering. Absent attributes retain the data provider's setting.
pub(crate) struct IcuOrdering {
    pub data_locale: &'static str,
    pub strength: Option<Strength>,
    pub case_level: Option<bool>,
    pub case_first: Option<CollationCaseFirst>,
    pub backwards: Option<bool>,
    pub normalization: Option<bool>,
    pub alternate_shifted: Option<bool>,
    pub max_variable: Option<MaxVariable>,
    pub numeric: Option<bool>,
}

impl IcuOrdering {
    pub(crate) fn for_resource(data_locale: &'static str) -> Self {
        Self {
            data_locale,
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
}

pub(crate) fn declared_ordering(locale: &str) -> Result<IcuOrdering, SQLError> {
    if let Some(resource) = super::installed_icu_sort_locale(locale) {
        return Ok(IcuOrdering::for_resource(resource));
    }
    let parsed = language_tag(locale);
    let (resource, _) = locale_data(locale, parsed.as_ref())?;
    let mut settings = IcuOrdering::for_resource(resource);
    if let Some(tag) = parsed {
        for (key, value) in tag.extensions.unicode.keywords.iter() {
            let value = value
                .as_single_subtag()
                .map_or("", |subtag| subtag.as_str());
            match key.as_str() {
                "ks" => {
                    settings.strength = Some(match value {
                        "level1" => Strength::Primary,
                        "level2" => Strength::Secondary,
                        "level3" => Strength::Tertiary,
                        "level4" => Strength::Quaternary,
                        "identic" => Strength::Identical,
                        _ => return Err(invalid(locale)),
                    })
                }
                "kf" => {
                    settings.case_first = Some(match value {
                        "upper" => CollationCaseFirst::Upper,
                        "lower" => CollationCaseFirst::Lower,
                        "false" => CollationCaseFirst::False,
                        _ => return Err(invalid(locale)),
                    })
                }
                "kc" => settings.case_level = Some(value != "false"),
                "kb" => settings.backwards = Some(value != "false"),
                "kk" => settings.normalization = Some(value != "false"),
                "kn" => settings.numeric = Some(value != "false"),
                "ka" => settings.alternate_shifted = Some(value == "shifted"),
                "kv" => {
                    settings.max_variable = Some(match value {
                        "space" => MaxVariable::Space,
                        "punct" => MaxVariable::Punctuation,
                        "symbol" => MaxVariable::Symbol,
                        "currency" => MaxVariable::Currency,
                        _ => return Err(invalid(locale)),
                    })
                }
                _ => {}
            }
        }
    }
    Ok(settings)
}
