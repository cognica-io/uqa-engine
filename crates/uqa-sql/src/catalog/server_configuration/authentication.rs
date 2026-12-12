//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Source records shared by authentication rules, identity maps and @file expansion.

use super::{
    files::{Include, ServerConfigurationFiles, Source},
    Arc, ConfigurationView, Value,
};

mod hba;
mod options;

struct Token {
    text: String,
    quoted: bool,
}

impl Token {
    fn check_pattern(&self) -> Result<(), String> {
        if let Some(pattern) = self.text.strip_prefix('/') {
            crate::expr::validate_authentication_pattern(pattern).map_err(|error| {
                format!(
                    "invalid regular expression \"{pattern}\": {}",
                    error.message()
                )
            })?;
        }
        Ok(())
    }
}

type Field = Vec<Token>;
type Record = Vec<Field>;
type Parsed = Result<Record, String>;

pub(super) enum FileKind {
    HBA,
    Ident,
}

struct Fields {
    values: Vec<Value>,
    warning: Option<String>,
}

impl FileKind {
    pub(super) fn rows(
        &self,
        files: &ServerConfigurationFiles,
    ) -> std::io::Result<Arc<[Vec<Value>]>> {
        let (root, view) = match self {
            Self::HBA => (&files.hba, ConfigurationView::HBAFileRules),
            Self::Ident => (&files.ident, ConfigurationView::IdentFileMappings),
        };
        let mut rows = Vec::new();
        let mut ordinal = 0_i64;
        if let Some(source) = files.root(root.as_deref())? {
            walk(files, &source, &mut |source, line, entry| {
                let result = entry.and_then(|record| match self {
                    Self::HBA => hba::parse(record, files),
                    Self::Ident => ident(record),
                });
                let (fields, error) = match result {
                    Ok(Fields { values, warning }) => (values, warning),
                    Err(message) => (Vec::new(), Some(message)),
                };
                let number = if error.is_none() {
                    ordinal += 1;
                    Value::Int(ordinal)
                } else {
                    Value::Null
                };
                let mut row = vec![number, Value::Str(source.name()), Value::Int(line as i64)];
                row.extend(fields);
                row.resize_with(view.fields().names.len() - 1, || Value::Null);
                row.push(error.map_or(Value::Null, Value::Str));
                rows.push(row);
            });
        }
        Ok(rows.into())
    }
}

fn ident(record: Record) -> Result<Fields, String> {
    let mut fields = record.into_iter();
    let mut values = Vec::new();
    for user in [false, true, true] {
        let field = fields.next().ok_or("missing entry at end of line")?;
        if field.len() > 1 {
            return Err("multiple values in ident field".into());
        }
        let token = field
            .into_iter()
            .next()
            .ok_or("missing entry at end of line")?;
        if user {
            token.check_pattern()?;
        }
        values.push(Value::Str(token.text));
    }
    Ok(Fields {
        values,
        warning: None,
    })
}

fn walk(
    files: &ServerConfigurationFiles,
    source: &Source<'_>,
    visit: &mut dyn FnMut(&Source<'_>, usize, Parsed),
) {
    let mut lines = source.text.lines().enumerate();
    while let Some((offset, first)) = lines.next() {
        let mut line = first.to_string();
        let mut previous = 0;
        while line.len() > previous && line.ends_with('\\') {
            line.pop();
            previous = line.len();
            let Some((_, next)) = lines.next() else {
                break;
            };
            line.push_str(next);
        }
        let mut entry = fields(files, source, &line);
        if let Ok(record) = &entry {
            if record.is_empty() {
                continue;
            }
            if let [first, second] = record.as_slice() {
                if let Some(kind) = Include::parse(&first[0].text) {
                    match files.include(source, kind, &second[0].text) {
                        Ok(children) => {
                            for child in children {
                                walk(files, &child, visit);
                            }
                            continue;
                        }
                        Err(reason) => {
                            entry = Err(reason.authentication());
                        }
                    }
                }
            }
        }
        visit(source, offset + 1, entry);
    }
}

fn fields(files: &ServerConfigurationFiles, source: &Source<'_>, line: &str) -> Parsed {
    let mut record = Vec::new();
    let mut field = Vec::new();
    let mut input = line.chars().peekable();
    while let Some(c) = input.next_if(|&c| c != '#') {
        if c == ',' || c.is_ascii_whitespace() {
            continue;
        }
        let quoted = c == '"';
        let mut in_quote = quoted;
        let mut text = String::new();
        if !quoted {
            text.push(c);
        }
        while let Some(&next) = input.peek() {
            if !in_quote && (next.is_ascii_whitespace() || matches!(next, ',' | '#')) {
                break;
            }
            input.next();
            match next {
                '"' if in_quote && input.next_if_eq(&'"').is_some() => text.push('"'),
                '"' => {
                    in_quote = !in_quote;
                }
                _ => text.push(next),
            }
        }
        if !quoted && text.starts_with('@') && text.len() > 1 {
            let included = files
                .include(source, Include::File, &text[1..])
                .map_err(|reason| reason.authentication())?;
            for child in included {
                let mut error = None;
                walk(files, &child, &mut |_, _, entry| match entry {
                    Ok(expanded) => field.extend(expanded.into_iter().flatten()),
                    Err(reason) => {
                        error = Some(reason);
                    }
                });
                if let Some(reason) = error {
                    return Err(reason);
                }
            }
        } else {
            field.push(Token { text, quoted });
        }
        if input.next_if_eq(&',').is_none() && !field.is_empty() {
            record.push(std::mem::take(&mut field));
        }
    }
    if !field.is_empty() {
        record.push(field);
    }
    Ok(record)
}
