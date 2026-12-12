//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parse the file sequence first. Name validation gates the whole set, then only surviving values are checked.

use super::{
    files::{Include, ServerConfigurationFiles, Source},
    Arc, Value,
};
use crate::semantics::parameters::{
    catalog::find_parameter,
    custom::valid_custom_name,
    definition::{ParameterBehavior, ParameterContext, ParameterDefinition},
    value::checked_setting,
};
use std::collections::BTreeSet;

#[derive(Clone)]
struct Entry<'a> {
    source: &'a std::path::Path,
    line: usize,
    definition: Option<&'static ParameterDefinition>,
    setting: Option<(&'a str, String)>,
    error: Option<String>,
    applied: bool,
}

impl Entry<'_> {
    fn reject(&mut self) {
        self.applied = false;
        self.error = Some("setting could not be applied".into());
    }

    fn values(self, sequence: usize) -> Vec<Value> {
        let (name, value) = self.setting.map_or((Value::Null, Value::Null), |(n, v)| {
            (Value::Str(n.into()), Value::Str(v))
        });
        vec![
            Value::Str(self.source.to_string_lossy().into_owned()),
            Value::Int(self.line as i64),
            Value::Int(sequence as i64),
            name,
            value,
            Value::Bool(self.applied),
            self.error.map_or(Value::Null, Value::Str),
        ]
    }
}

/// A referenced role can be created or dropped while the host files stay unchanged.
#[derive(Default)]
pub(super) struct Settings {
    pub records: Arc<[Vec<Value>]>,
    pub roles: Vec<RoleSetting>,
}

pub(super) struct RoleSetting {
    pub index: usize,
    pub role: String,
    pub rejected: Arc<[Value]>,
}

pub(super) fn rows(files: &ServerConfigurationFiles) -> std::io::Result<Settings> {
    let mut entries = Vec::new();
    for path in [&files.settings, &files.overrides] {
        if let Some(source) = files.root(path.as_deref())? {
            if !read(files, &source, &mut entries) {
                break;
            }
        }
    }
    if entries.iter().all(|item| item.error.is_none()) {
        validate(&mut entries);
    }
    let mut roles = Vec::new();
    let records = entries
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            if entry.applied {
                if let (Some(definition), Some((_, value))) =
                    (entry.definition, entry.setting.as_ref())
                {
                    if matches!(
                        definition.behavior,
                        ParameterBehavior::Role | ParameterBehavior::SessionAuthorization
                    ) && value != &definition.boot_setting()
                    {
                        let mut invalid = entry.clone();
                        invalid.reject();
                        roles.push(RoleSetting {
                            index,
                            role: value.clone(),
                            rejected: invalid.values(index + 1).into(),
                        });
                    }
                }
            }
            entry.values(index + 1)
        })
        .collect();
    Ok(Settings { records, roles })
}

fn validate(entries: &mut [Entry<'_>]) {
    for entry in entries.iter_mut() {
        if let Some((name, _)) = entry.setting {
            if entry.definition.is_none() && !valid_custom_name(name) {
                entry.error = Some("unrecognized configuration parameter".into());
            }
        }
    }
    if entries.iter().any(|item| item.error.is_some()) {
        return;
    }
    let mut seen = BTreeSet::new();
    for entry in entries.iter_mut().rev() {
        let Some((name, ref value)) = entry.setting else {
            continue;
        };
        let Some(definition) = entry.definition else {
            // Custom placeholders have no definition during duplicate detection.
            entry.applied = true;
            continue;
        };
        if !seen.insert(name) {
            continue;
        }
        let boot = definition.boot_setting();
        let parsed = checked_setting(definition, value, &boot, &boot);
        entry.applied = match (definition.context, definition.behavior) {
            (ParameterContext::Internal, _) | (_, ParameterBehavior::TransactionDeferrable) => {
                false
            }
            (ParameterContext::Postmaster, _) | (_, ParameterBehavior::TransactionIsolation) => {
                parsed.is_ok_and(|v| v == boot)
            }
            (_, ParameterBehavior::ClientEncoding) => {
                parsed.is_ok_and(|v| crate::catalog::conversions::encoding_id(&v) >= 0)
            }
            _ => parsed.is_ok(),
        };
        if !entry.applied {
            entry.reject();
        }
    }
}

fn read<'a>(
    files: &'a ServerConfigurationFiles,
    source: &Source<'a>,
    entries: &mut Vec<Entry<'a>>,
) -> bool {
    let mut valid = true;
    for (offset, line) in source.text.lines().enumerate() {
        let text = line.trim_start();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let mut item = Entry {
            source: source.path,
            line: offset + 1,
            definition: None,
            setting: None,
            error: None,
            applied: false,
        };
        let Some((name, value)) = assignment(text) else {
            item.error = Some("syntax error".into());
            entries.push(item);
            return false;
        };
        if let Some(kind) = Include::parse(&name.to_ascii_lowercase()) {
            match files.include(source, kind, &value) {
                Ok(children) => {
                    for child in children {
                        if !read(files, &child, entries) {
                            valid = false;
                            break;
                        }
                    }
                    continue;
                }
                Err(reason) => {
                    item.error = Some(reason.settings());
                    valid = false;
                }
            }
        } else {
            item.definition = find_parameter(name);
            item.setting = Some((name, value));
        }
        entries.push(item);
    }
    valid
}

fn letter(c: char) -> bool {
    !c.is_ascii() || c.is_ascii_alphabetic() || c == '_'
}

fn identifier(text: &str) -> bool {
    text.starts_with(letter) && text.chars().all(|c| letter(c) || c.is_ascii_digit())
}

fn qualified(text: &str) -> bool {
    text.split_once('.')
        .is_some_and(|(schema, name)| identifier(schema) && identifier(name))
}

fn assignment(text: &str) -> Option<(&str, String)> {
    let end = text.find(|c: char| !letter(c) && !c.is_ascii_digit() && c != '.')?;
    let (name, rest) = text.split_at(end);
    if !identifier(name) && !qualified(name) {
        return None;
    }
    let rest = rest.trim_start();
    let value = rest.strip_prefix('=').unwrap_or(rest).trim_start();
    if let Some(content) = value.strip_prefix('\'') {
        return unquote(content).map(|v| (name, v));
    }
    let raw = value.split('#').next()?.trim_end();
    // A qualified identifier is a name token, never an unquoted value token.
    let valid = if raw.starts_with(letter) {
        !qualified(raw)
            && raw
                .chars()
                .all(|c| letter(c) || c.is_ascii_digit() || "-.:/".contains(c))
    } else {
        let number = raw.strip_prefix(['+', '-']).unwrap_or(raw);
        let integer = number.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        (!integer.is_empty() && integer.bytes().all(|b| b.is_ascii_digit()))
            || (number.contains('.') && (number == "." || number.parse::<f64>().is_ok()))
            || number.strip_prefix("0x").is_some_and(|hex| {
                hex.starts_with(|c: char| c.is_ascii_hexdigit())
                    && hex
                        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit())
            })
    };
    valid.then(|| (name, raw.into()))
}

/// Quoted file strings use bytewise octal escapes as well as doubled apostrophes.
fn unquote(content: &str) -> Option<String> {
    let mut bytes = content.bytes().peekable();
    let mut value = Vec::new();
    while let Some(byte) = bytes.next() {
        value.push(match byte {
            b'\'' if bytes.next_if_eq(&b'\'').is_some() => b'\'',
            b'\'' => {
                if bytes
                    .find(|c| !c.is_ascii_whitespace())
                    .is_some_and(|c| c != b'#')
                {
                    return None;
                }
                value.truncate(value.iter().position(|&c| c == 0).unwrap_or(value.len()));
                return String::from_utf8(value).ok();
            }
            b'\\' => match bytes.next()? {
                b'b' => 8,
                b'f' => 12,
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                digit @ b'0'..=b'7' => {
                    let mut octal = digit - b'0';
                    for _ in 0..2 {
                        let Some(digit) = bytes.next_if(|c| matches!(*c, b'0'..=b'7')) else {
                            break;
                        };
                        octal = (octal << 3) | (digit - b'0');
                    }
                    octal
                }
                other => other,
            },
            other => other,
        });
    }
    None
}
