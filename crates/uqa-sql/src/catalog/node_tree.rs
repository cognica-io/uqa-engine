//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` node-tree text used by stored catalog expressions.

use std::fmt;

use crate::SQLError;

mod dependencies;
pub use dependencies::ExpressionDependencyCatalog;
mod read;
mod select;
pub use read::parse;
pub mod deparse;
pub mod expressions;
mod types;
mod values;
pub use values::constant_with_source as constant;
#[cfg(test)]
pub(crate) use values::numeric::encode as encode_numeric_datum;
pub(crate) use values::numeric::{
    decode_with_control as decode_numeric_datum_with_control,
    encode_with_control as encode_numeric_datum_with_control,
    hash_with_control as hash_numeric_with_control,
};
pub(crate) use values::temporal::{
    decode as decode_temporal_datum, encode_inline as encode_temporal_datum_inline,
};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub kind: String,
    pub fields: Vec<(String, Field)>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Field {
    Null,
    Atom(String),
    String(String),
    /// A quoted `PostgreSQL` String value in a node list, rather than a bare field token.
    StringValue(String),
    Node(Node),
    List(Vec<Field>),
    /// `PostgreSQL` writes by-value Datums at machine-word width even when the declared type is narrower.
    Datum {
        length: usize,
        bytes: Vec<u8>,
    },
}

impl Field {
    /// Visit expression nodes at their SQL query depth. Returning false skips the children of a node already accounted for.
    fn visit_query_nodes(
        &self,
        depth: usize,
        visit: &mut impl FnMut(&Node, usize) -> Result<bool, SQLError>,
    ) -> Result<(), SQLError> {
        match self {
            Self::Node(node) if visit(node, depth)? => {
                let child_depth = depth + usize::from(node.kind == "QUERY");
                for (_, child) in &node.fields {
                    child.visit_query_nodes(child_depth, visit)?;
                }
            }
            Self::List(items) => {
                for item in items {
                    item.visit_query_nodes(depth, visit)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Node {
    pub fn new(
        kind: impl Into<String>,
        fields: impl IntoIterator<Item = (&'static str, Field)>,
    ) -> Self {
        Self {
            kind: kind.into(),
            fields: fields
                .into_iter()
                .map(|(name, value)| (name.into(), value))
                .collect(),
        }
    }

    pub fn field(&self, name: &str) -> Result<&Field, SQLError> {
        self.fields
            .iter()
            .find_map(|(field, value)| (field == name).then_some(value))
            .ok_or_else(|| invalid(format!("missing {name} in {} node", self.kind)))
    }

    pub fn integer(&self, name: &str) -> Result<i64, SQLError> {
        match self.field(name)? {
            Field::Atom(value) => value
                .parse()
                .map_err(|_| invalid(format!("invalid integer field {name}"))),
            _ => Err(invalid(format!("invalid integer field {name}"))),
        }
    }

    fn oid(&self, name: &str) -> Result<u32, SQLError> {
        u32::try_from(self.integer(name)?).map_err(|_| invalid(format!("invalid OID in {name}")))
    }

    pub fn boolean(&self, name: &str) -> Result<bool, SQLError> {
        match self.field(name)? {
            Field::Atom(value) if value == "true" => Ok(true),
            Field::Atom(value) if value == "false" => Ok(false),
            _ => Err(invalid(format!("invalid boolean field {name}"))),
        }
    }
}

/// Integer and OID lists in a stored node carry their element tag before the values.
fn number_list<T: std::str::FromStr>(
    node: &Node,
    name: &str,
    tag: &str,
) -> Result<Vec<T>, SQLError> {
    let values = list(node, name)?;
    if values.is_empty() {
        return Ok(Vec::new());
    }
    let [Field::Atom(kind), values @ ..] = values else {
        return Err(invalid(format!("invalid {name} list")));
    };
    if kind != tag {
        return Err(invalid(format!("invalid {name} list tag")));
    }
    values
        .iter()
        .map(|item| match item {
            Field::Atom(value) => value
                .parse()
                .map_err(|_| invalid(format!("invalid {name} element"))),
            _ => Err(invalid(format!("invalid {name} element"))),
        })
        .collect()
}

impl From<i64> for Field {
    fn from(value: i64) -> Self {
        Self::Atom(value.to_string())
    }
}

impl From<pg_query::protobuf::CoercionForm> for Field {
    fn from(form: pg_query::protobuf::CoercionForm) -> Self {
        select::native_discriminant(form)
    }
}

impl From<bool> for Field {
    fn from(value: bool) -> Self {
        Self::Atom(value.to_string())
    }
}

impl From<Node> for Field {
    fn from(value: Node) -> Self {
        Self::Node(value)
    }
}

impl fmt::Display for Node {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(output, "{{{}", self.kind)?;
        for (name, value) in &self.fields {
            write!(output, " :{name} {value}")?;
        }
        output.write_str("}")
    }
}

impl fmt::Display for Field {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => output.write_str("<>"),
            Self::Atom(value) => output.write_str(value),
            Self::String(value) => write_token(output, value),
            Self::StringValue(value) => {
                output.write_str("\"")?;
                if !value.is_empty() {
                    write_token(output, value)?;
                }
                output.write_str("\"")
            }
            Self::Node(node) => node.fmt(output),
            Self::List(values) => {
                output.write_str("(")?;
                for (index, value) in values.iter().enumerate() {
                    if index != 0 {
                        output.write_str(" ")?;
                    }
                    value.fmt(output)?;
                }
                output.write_str(")")
            }
            Self::Datum { length, bytes } => {
                write!(output, "{length} [")?;
                for byte in bytes {
                    // PostgreSQL promotes native C char, whose signedness is platform-specific.
                    write!(output, " {}", std::ffi::c_char::from_ne_bytes([*byte]))?;
                }
                output.write_str(" ]")
            }
        }
    }
}

fn list<'a>(node: &'a Node, name: &str) -> Result<&'a [Field], SQLError> {
    match node.field(name)? {
        Field::List(values) => Ok(values),
        Field::Null => Ok(&[]),
        _ => Err(invalid(format!("expected node list in {name}"))),
    }
}

fn write_token(output: &mut fmt::Formatter<'_>, value: &str) -> fmt::Result {
    if value.is_empty() {
        return output.write_str("\"\"");
    }
    let mut bytes = value.bytes();
    let first = bytes.next().expect("nonempty token");
    if matches!(first, b'<' | b'"')
        || first.is_ascii_digit()
        || (matches!(first, b'+' | b'-')
            && bytes
                .next()
                .is_some_and(|byte| byte.is_ascii_digit() || byte == b'.'))
    {
        output.write_str("\\")?;
    }
    for character in value.chars() {
        if matches!(character, ' ' | '\n' | '\t' | '(' | ')' | '{' | '}' | '\\') {
            output.write_str("\\")?;
        }
        write!(output, "{character}")?;
    }
    Ok(())
}

pub(super) fn invalid(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX000".into(),
        message: message.into(),
    }
}

#[cfg(test)]
pub(in crate::catalog) mod tests;

// PostgreSQL stores the zero-based XmlExprOp value. The protobuf
// declaration reserves its first variant for absent values.
const XML_PARSE_OPERATION: i64 = pg_query::protobuf::XmlExprOp::IsXmlparse as i64
    - pg_query::protobuf::XmlExprOp::IsXmlconcat as i64;
