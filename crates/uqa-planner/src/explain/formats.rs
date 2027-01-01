//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stream JSON, XML and YAML from the same borrowed properties into an admitted destination.

use super::properties::{Kind, Property, View};
use uqa_core::memory::{Produced, ProductionControl, ProductionString};
use uqa_sql::{explain::ExplainFormat, SQLError};

struct Writer<'a> {
    output: ProductionString<'a>,
    control: ProductionControl<'a>,
}

pub(super) fn render(
    query: &Property<'_>,
    format: ExplainFormat,
    utility: Option<&str>,
    control: ProductionControl<'_>,
) -> Result<Produced<String>, SQLError> {
    let mut writer = Writer {
        output: ProductionString::new(control),
        control,
    };
    match format {
        ExplainFormat::Json => {
            writer.output.push_str("[\n  ")?;
            writer.json(View::Native(query), 1)?;
            writer.output.push_str("\n]")?;
        }
        ExplainFormat::XML => {
            writer
                .output
                .push_str("<explain xmlns=\"http://www.postgresql.org/2009/explain\">\n")?;
            if let Some(label) = utility {
                writer.output.push_str("  <")?;
                writer.xml_tag(label)?;
                writer.output.push_str(" />\n")?;
            } else {
                writer.xml("Query", View::Native(query), 1)?;
            }
            writer.output.push_str("</explain>")?;
        }
        ExplainFormat::Yaml => {
            writer.output.push_str("- ")?;
            writer.yaml(View::Native(query), 1)?;
        }
        ExplainFormat::Text => unreachable!("text plans use their native line renderer"),
    }
    Ok(writer.output.finish()?)
}

pub(super) fn json(
    property: &Property<'_>,
    control: ProductionControl<'_>,
) -> Result<Produced<String>, SQLError> {
    let mut writer = Writer {
        output: ProductionString::new(control),
        control,
    };
    writer.json(View::Native(property), 0)?;
    Ok(writer.output.finish()?)
}

impl Writer<'_> {
    fn indent(&mut self, depth: usize) -> Result<(), SQLError> {
        for _ in 0..depth {
            self.output.push_str("  ")?;
        }
        Ok(())
    }

    fn quoted(&mut self, text: &str) -> Result<(), SQLError> {
        let quoted = uqa_sql::expr::quote_json_string_with_control(text, &self.control)?;
        self.output.push_str(&quoted)?;
        Ok(())
    }

    fn json(&mut self, value: View<'_>, depth: usize) -> Result<(), SQLError> {
        self.control.check()?;
        match value.kind() {
            Kind::Null => self.output.push_str("null")?,
            Kind::Bool(value) => self.output.push_str(if value { "true" } else { "false" })?,
            Kind::Text(text) => self.quoted(text)?,
            Kind::Number(value) => self
                .output
                .push_str(&self.control.format(format_args!("{value}"))?)?,
            Kind::Object(fields) => {
                self.output.push('{')?;
                let mut fields = fields.peekable();
                let empty = fields.peek().is_none();
                while let Some((key, value)) = fields.next() {
                    self.output.push('\n')?;
                    self.indent(depth + 1)?;
                    self.quoted(key)?;
                    self.output.push_str(": ")?;
                    self.json(value, depth + 1)?;
                    if fields.peek().is_some() {
                        self.output.push(',')?;
                    }
                }
                if !empty {
                    self.output.push('\n')?;
                    self.indent(depth)?;
                }
                self.output.push('}')?;
            }
            Kind::Array(values) => {
                self.output.push('[')?;
                let mut values = values.peekable();
                let empty = values.peek().is_none();
                while let Some(value) = values.next() {
                    self.output.push('\n')?;
                    self.indent(depth + 1)?;
                    self.json(value, depth + 1)?;
                    if values.peek().is_some() {
                        self.output.push(',')?;
                    }
                }
                if !empty {
                    self.output.push('\n')?;
                    self.indent(depth)?;
                }
                self.output.push(']')?;
            }
        }
        Ok(())
    }

    fn xml_tag(&mut self, key: &str) -> Result<(), SQLError> {
        if !key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            self.output.push_str("Property-")?;
        }
        for c in key.chars() {
            self.output
                .push(if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '-'
                })?;
        }
        Ok(())
    }

    fn xml_text(&mut self, text: &str) -> Result<(), SQLError> {
        for c in text.chars() {
            match c {
                '&' => self.output.push_str("&amp;")?,
                '<' => self.output.push_str("&lt;")?,
                '>' => self.output.push_str("&gt;")?,
                '\r' => self.output.push_str("&#x0d;")?,
                c => self.output.push(c)?,
            }
        }
        Ok(())
    }

    fn xml(&mut self, key: &str, value: View<'_>, depth: usize) -> Result<(), SQLError> {
        self.control.check()?;
        self.indent(depth)?;
        self.output.push('<')?;
        self.xml_tag(key)?;
        self.output.push('>')?;
        match value.kind() {
            Kind::Object(fields) => {
                self.output.push('\n')?;
                for (key, value) in fields {
                    self.xml(key, value, depth + 1)?;
                }
                self.indent(depth)?;
            }
            Kind::Array(values) => {
                self.output.push('\n')?;
                for value in values {
                    self.xml("Item", value, depth + 1)?;
                }
                self.indent(depth)?;
            }
            Kind::Text(text) => self.xml_text(text)?,
            Kind::Null => {}
            Kind::Bool(value) => self.output.push_str(if value { "true" } else { "false" })?,
            Kind::Number(value) => self
                .output
                .push_str(&self.control.format(format_args!("{value}"))?)?,
        }
        self.output.push_str("</")?;
        self.xml_tag(key)?;
        self.output.push_str(">\n")?;
        Ok(())
    }

    /// The caller emits the first indentation or sequence marker. Mapping
    /// labels belong to EXPLAIN. Scalar strings, including SQL identifiers
    /// and expressions, keep the same quoted representation as JSON.
    fn yaml(&mut self, value: View<'_>, depth: usize) -> Result<(), SQLError> {
        self.control.check()?;
        match value.kind() {
            Kind::Object(fields) => {
                let mut fields = fields.peekable();
                if fields.peek().is_none() {
                    self.output.push_str("{}")?;
                }
                for (index, (key, child)) in fields.enumerate() {
                    if index != 0 {
                        self.yaml_line(depth)?;
                    }
                    self.output.push_str(key)?;
                    self.output.push_str(": ")?;
                    let nested = match child.kind() {
                        Kind::Object(mut fields) => fields.next().is_some(),
                        Kind::Array(mut values) => values.next().is_some(),
                        _ => false,
                    };
                    if nested {
                        self.yaml_line(depth + 1)?;
                    }
                    self.yaml(child, depth + 1)?;
                }
            }
            Kind::Array(values) => {
                let mut values = values.peekable();
                if values.peek().is_none() {
                    self.output.push_str("[]")?;
                }
                for (index, element) in values.enumerate() {
                    if index != 0 {
                        self.yaml_line(depth)?;
                    }
                    self.output.push_str("- ")?;
                    self.yaml(element, depth + 1)?;
                }
            }
            _ => self.json(value, depth)?,
        }
        Ok(())
    }

    fn yaml_line(&mut self, depth: usize) -> Result<(), SQLError> {
        self.output.push('\n')?;
        self.indent(depth)
    }
}
