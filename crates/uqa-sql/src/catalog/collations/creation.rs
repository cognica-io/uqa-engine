//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve `CREATE COLLATION` options in `PostgreSQL`'s diagnostic order before opening the provider.

use super::{CollationDefinition, CollationLocale};
use crate::{
    ast::{CollationOption, DefinitionOption},
    SQLError,
};
use std::borrow::Cow;
use uqa_core::memory::ProductionControl;

pub enum CollationSource<'a> {
    Copy(&'a [String]),
    Define(CollationDefinition<Cow<'a, str>>),
}

#[derive(Default)]
struct Options<'a> {
    from: Option<&'a CollationOption>,
    provider: Option<&'a DefinitionOption>,
    locale: Option<&'a DefinitionOption>,
    collate: Option<&'a DefinitionOption>,
    ctype: Option<&'a DefinitionOption>,
    deterministic: Option<&'a DefinitionOption>,
    rules: Option<&'a DefinitionOption>,
    version: Option<&'a DefinitionOption>,
}

fn error(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}

fn conflict(detail: Option<&str>) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "42601".into(),
        message: "conflicting or redundant options".into(),
        detail: detail.map(str::to_owned),
        hint: None,
    }
}

fn required<'a>(value: Option<Cow<'a, str>>, name: &str) -> Result<Cow<'a, str>, SQLError> {
    value.ok_or_else(|| error("42P17", format!("parameter \"{name}\" must be specified")))
}

enum Provider {
    Builtin,
    Libc,
    ICU,
}

impl Provider {
    fn parse(name: &str) -> Result<Self, SQLError> {
        if name.eq_ignore_ascii_case("builtin") {
            Ok(Self::Builtin)
        } else if name.eq_ignore_ascii_case("libc") {
            Ok(Self::Libc)
        } else if name.eq_ignore_ascii_case("icu") {
            Ok(Self::ICU)
        } else {
            Err(error(
                "42P17",
                format!("unrecognized collation provider: {name}"),
            ))
        }
    }
}

impl<'a> Options<'a> {
    fn insert(&mut self, option: &'a CollationOption) -> Result<(), SQLError> {
        let duplicate = match option {
            CollationOption::From(_) => self.from.replace(option).is_some(),
            CollationOption::Attribute(setting) if setting.name == "from" => {
                self.from.replace(option).is_some()
            }
            CollationOption::Attribute(setting) => {
                let slot = match setting.name.as_str() {
                    "provider" => &mut self.provider,
                    "locale" => &mut self.locale,
                    "lc_collate" => &mut self.collate,
                    "lc_ctype" => &mut self.ctype,
                    "deterministic" => &mut self.deterministic,
                    "rules" => &mut self.rules,
                    "version" => &mut self.version,
                    name => {
                        return Err(error(
                            "42601",
                            format!("collation attribute \"{name}\" not recognized"),
                        ))
                    }
                };
                slot.replace(setting).is_some()
            }
        };
        if duplicate {
            return Err(conflict(None));
        }
        Ok(())
    }

    fn definition(self) -> Result<CollationDefinition<Cow<'a, str>>, SQLError> {
        let provider = self.provider.map(DefinitionOption::text).transpose()?;
        let deterministic = self
            .deterministic
            .map(DefinitionOption::boolean)
            .transpose()?
            .unwrap_or(true);
        let rules = self.rules.map(DefinitionOption::text).transpose()?;
        let version = self.version.map(DefinitionOption::text).transpose()?;
        let provider = Provider::parse(provider.as_deref().unwrap_or("libc"))?;
        let locale = self.locale.map(DefinitionOption::text).transpose()?;
        let collate = self.collate.map(DefinitionOption::text).transpose()?;
        let ctype = self.ctype.map(DefinitionOption::text).transpose()?;
        let (locale, encoding) = match provider {
            Provider::Builtin => {
                let name = required(locale, "locale")?;
                let (canonical, encoding) = match name.as_ref() {
                    "C" => ("C", -1),
                    "C.UTF-8" | "C.UTF8" => ("C.UTF-8", 6),
                    super::PG_UNICODE_FAST => (super::PG_UNICODE_FAST, 6),
                    _ => {
                        return Err(error(
                            "42809",
                            format!("invalid locale name \"{name}\" for builtin provider"),
                        ))
                    }
                };
                (CollationLocale::Builtin(canonical.into()), encoding)
            }
            Provider::Libc => {
                let (collate, ctype) = match locale {
                    Some(locale) => (locale.clone(), locale),
                    None => (
                        required(collate, "lc_collate")?,
                        required(ctype, "lc_ctype")?,
                    ),
                };
                (CollationLocale::Libc { collate, ctype }, 6)
            }
            Provider::ICU => (
                CollationLocale::ICU {
                    locale: required(locale, "locale")?,
                    rules,
                },
                -1,
            ),
        };
        if !matches!(locale, CollationLocale::ICU { .. }) {
            if !deterministic {
                return Err(error(
                    "0A000",
                    "nondeterministic collations not supported with this provider",
                ));
            }
            if self.rules.is_some() {
                return Err(error(
                    "42P17",
                    "ICU rules cannot be specified unless locale provider is ICU",
                ));
            }
        }
        Ok(CollationDefinition {
            locale,
            deterministic,
            encoding,
            version,
        })
    }
}

pub fn parse<'a>(
    parameters: &'a [CollationOption],
    control: &ProductionControl<'_>,
) -> Result<CollationSource<'a>, SQLError> {
    let mut options = Options::default();
    for option in parameters {
        control.check()?;
        options.insert(option)?;
    }
    if options.locale.is_some() && (options.collate.is_some() || options.ctype.is_some()) {
        return Err(conflict(Some(
            "LOCALE cannot be specified together with LC_COLLATE or LC_CTYPE.",
        )));
    }
    if let Some(source) = options.from {
        if parameters.len() != 1 {
            return Err(conflict(Some(
                "FROM cannot be specified together with any other options.",
            )));
        }
        return match source {
            CollationOption::From(name) => Ok(CollationSource::Copy(name)),
            CollationOption::Attribute(setting) if setting.value.is_none() => {
                Err(error("42601", "from requires a parameter"))
            }
            CollationOption::Attribute(_) => Err(error("42601", "argument of from must be a name")),
        };
    }
    options.definition().map(CollationSource::Define)
}

#[cfg(test)]
mod tests;
