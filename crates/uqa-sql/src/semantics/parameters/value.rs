//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parameter values read and shown as `PostgreSQL`'s `parse_and_validate_value` and `ShowGUCOption` do. A setting is kept as the text `pg_settings.setting` reports: an integer in base units, `on` or `off`, the canonical name of an enumerated value, or the string itself.

use super::definition::{
    EnumOption, ParameterBehavior, ParameterDefinition, ParameterFlags, ParameterKind,
};
use super::units::{parse_integer, show_integer_with_control};
use crate::SQLError;
use uqa_core::memory::{Produced, ProductionControl};

use super::identifier_list::split_identifier_list;
use crate::catalog::{access_methods::table_access_method, tablespaces::tablespace};

fn invalid_value(definition: &ParameterDefinition, value: &str, detail: String) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "22023".into(),
        message: invalid_value_message(definition, value),
        detail: Some(detail),
        hint: None,
    }
}

/// `pg_clean_ascii`: every byte outside printable ASCII written as `\xNN`, as `application_name` keeps it.
fn clean_ascii(value: &str) -> String {
    use std::fmt::Write;
    let mut cleaned = String::with_capacity(value.len());
    for byte in value.bytes() {
        if (32..127).contains(&byte) {
            cleaned.push(char::from(byte));
        } else {
            write!(cleaned, "\\x{byte:02x}").expect("writing into a String cannot fail");
        }
    }
    cleaned
}

/// Apply the definition's check hooks after parsing. File diagnostics retain the original text.
pub fn checked_setting(
    definition: &ParameterDefinition,
    raw: &str,
    current: &str,
    reset: &str,
) -> Result<String, SQLError> {
    let setting = parse_setting_with_context(definition, raw, current, reset)?;
    match definition.behavior {
        ParameterBehavior::ApplicationName => Ok(clean_ascii(&setting)),
        ParameterBehavior::SearchPath => {
            if split_identifier_list(&setting, b',').is_none() {
                return Err(invalid_value(
                    definition,
                    &setting,
                    "List syntax is invalid.".into(),
                ));
            }
            Ok(setting)
        }
        ParameterBehavior::DefaultWithOIDs if setting == "on" => Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "tables declared WITH OIDS are not supported".into(),
        }),
        ParameterBehavior::DefaultTablespace => {
            if !setting.is_empty() && tablespace(&setting).is_none() {
                return Err(invalid_value(
                    definition,
                    &setting,
                    format!("Tablespace \"{setting}\" does not exist."),
                ));
            }
            Ok(setting)
        }
        ParameterBehavior::DefaultTableAccessMethod => match table_access_method(&setting)? {
            Some(_) => Ok(setting),
            None if setting.is_empty() => Err(invalid_value(
                definition,
                &setting,
                format!("\"{}\" cannot be empty.", definition.name),
            )),
            None => Err(invalid_value(
                definition,
                &setting,
                format!("Table access method \"{setting}\" does not exist."),
            )),
        },
        _ => Ok(setting),
    }
}

/// Read `raw` as a value of `definition` and return the setting it stands for, or the error `SET` reports for it.
pub fn parse_setting(definition: &ParameterDefinition, raw: &str) -> Result<String, SQLError> {
    parse_setting_with_context(
        definition,
        raw,
        &definition.boot_setting(),
        &definition.boot_setting(),
    )
}

/// Read a setting with the session's current and reset values for partial assignments.
pub fn parse_setting_with_context(
    definition: &ParameterDefinition,
    raw: &str,
    current: &str,
    reset: &str,
) -> Result<String, SQLError> {
    if definition.behavior == ParameterBehavior::DateStyle {
        return super::datestyle::parse_setting(definition, raw, current, reset);
    }
    if definition.behavior == ParameterBehavior::TimeZone {
        return super::timezone::parse_setting(definition, raw);
    }
    if definition.behavior == ParameterBehavior::TimeZoneAbbreviations
        && uqa_core::TimeZoneAbbreviationSet::from_setting(raw).is_none()
    {
        return Err(SQLError::Routine {
            sqlstate: "22023".into(),
            message: invalid_value_message(definition, raw),
        });
    }
    match definition.kind {
        ParameterKind::Bool { .. } => parse_bool(raw)
            .map(|value| if value { "on" } else { "off" }.to_string())
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "22023".into(),
                message: format!("parameter \"{}\" requires a Boolean value", definition.name),
            }),
        ParameterKind::Real { min, max, .. } => {
            let value = crate::schema::relation_options::real_value(raw).ok_or_else(|| {
                SQLError::Routine {
                    sqlstate: "22023".into(),
                    message: invalid_value_message(definition, raw),
                }
            })?;
            if !(min..=max).contains(&value) {
                return Err(SQLError::Routine {
                    sqlstate: "22023".into(),
                    message: format!(
                        "{value} is outside the valid range for parameter \"{}\" ({min} .. {max})",
                        definition.name
                    ),
                });
            }
            Ok(value.to_string())
        }
        ParameterKind::Integer { min, max, unit, .. } => {
            let value = parse_integer(raw, unit).map_err(|hint| SQLError::Diagnostic {
                sqlstate: "22023".into(),
                message: invalid_value_message(definition, raw),
                detail: None,
                hint: hint.map(str::to_string),
            })?;
            if value < min || value > max {
                let unit = unit.map_or(String::new(), |unit| format!(" {}", unit.name()));
                return Err(SQLError::Routine {
                    sqlstate: "22023".into(),
                    message: format!(
                        "{value}{unit} is outside the valid range for parameter \"{}\" ({min}{unit} .. {max}{unit})",
                        definition.name
                    ),
                });
            }
            Ok(value.to_string())
        }
        ParameterKind::Enum { options, .. } => options
            .iter()
            .find(|option| option.name.eq_ignore_ascii_case(raw))
            .map(|option| enum_display(options, option.value).to_string())
            .ok_or_else(|| SQLError::Diagnostic {
                sqlstate: "22023".into(),
                message: invalid_value_message(definition, raw),
                detail: None,
                hint: Some(format!(
                    "Available values: {}.",
                    listed_enum_values(options).join(", ")
                )),
            }),
        ParameterKind::String { .. } => Ok(if definition.has_flag(ParameterFlags::IS_NAME) {
            crate::catalog::name::prefix(raw, 0).to_string()
        } else {
            raw.to_string()
        }),
    }
}

/// The notice `PostgreSQL` raises before it truncates a `GUC_IS_NAME` string that is longer than an identifier.
pub fn name_truncation_notice(definition: &ParameterDefinition, raw: &str) -> Option<String> {
    let truncated = crate::catalog::name::prefix(raw, 0);
    (matches!(definition.kind, ParameterKind::String { .. })
        && definition.has_flag(ParameterFlags::IS_NAME)
        && truncated.len() < raw.len())
    .then(|| format!("identifier \"{raw}\" will be truncated to \"{truncated}\""))
}

/// `invalid value for parameter "name": "value"`, the message of a value that does not parse or that a check rejects.
pub fn invalid_value_message(definition: &ParameterDefinition, raw: &str) -> String {
    format!(
        "invalid value for parameter \"{}\": \"{raw}\"",
        definition.name
    )
}

/// Show `setting` as `SHOW` and `current_setting` report it: an integer in the greatest unit that divides it.
pub fn show_setting(definition: &ParameterDefinition, setting: &str) -> String {
    show_setting_with_control(definition, setting, &ProductionControl::uncontrolled())
        .expect("ordinary setting formatting")
        .into_uncontrolled()
        .expect("ordinary setting")
}

pub fn show_setting_with_control(
    definition: &ParameterDefinition,
    setting: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>, SQLError> {
    if let ParameterKind::Integer { unit, .. } = definition.kind {
        if let Ok(value) = setting.parse::<i64>() {
            return show_integer_with_control(value, unit, control);
        }
    }
    Ok(control.copy_text(setting)?)
}

/// The names of an enumerated parameter's values that `pg_settings.enumvals` lists.
pub fn listed_enum_values(options: &[EnumOption]) -> Vec<&'static str> {
    options
        .iter()
        .filter(|option| !option.hidden)
        .map(|option| option.name)
        .collect()
}

/// The name an enumerated value displays as: the first option with that value.
pub(super) fn enum_display(options: &[EnumOption], value: u8) -> &'static str {
    options
        .iter()
        .find(|option| option.value == value)
        .map(|option| option.name)
        .expect("enumerated value has a name")
}

/// `parse_bool`: a prefix of `true`, `false`, `yes` or `no`, at least two letters of `on` or `off`, or `1` or `0`, in any case.
pub fn parse_bool(raw: &str) -> Option<bool> {
    let lower = raw.to_ascii_lowercase();
    let prefix_of = |word: &str| !lower.is_empty() && word.starts_with(lower.as_str());
    match lower.as_bytes().first()? {
        b't' if prefix_of("true") => Some(true),
        b'f' if prefix_of("false") => Some(false),
        b'y' if prefix_of("yes") => Some(true),
        b'n' if prefix_of("no") => Some(false),
        b'o' if lower.len() >= 2 && prefix_of("on") => Some(true),
        b'o' if lower.len() >= 2 && prefix_of("off") => Some(false),
        b'1' if lower.len() == 1 => Some(true),
        b'0' if lower.len() == 1 => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
