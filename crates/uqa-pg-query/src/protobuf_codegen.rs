//! Deterministic postprocessing of Prost's generated PostgreSQL Node oneof and AST location stripping.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

pub(crate) fn bounded_node_oneof(mut source: String) -> std::io::Result<String> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "unexpected generated Node oneof",
        )
    };
    let module = "pub mod node {\n";
    let start = source.find(module).ok_or_else(invalid)? + module.len();
    let end = start + source[start..].find("\n}\n").ok_or_else(invalid)?;
    let body = &source[start..end];
    let derive = "#[derive(Clone, PartialEq, ::prost::Oneof)]";
    if body.matches(derive).count() != 1 || !body.contains("pub enum Node {") {
        return Err(invalid());
    }
    let body = body.replace(derive, "#[derive(Clone, PartialEq)]");
    source.replace_range(
        start..end,
        &format!("    bounded_message_oneof! {{\n{body}\n    }}"),
    );
    Ok(source)
}

#[cfg_attr(test, allow(dead_code))]
fn advance_attr_depth(depth: &mut isize, trimmed: &str) -> bool {
    if *depth == 0 && !trimmed.starts_with("#[") {
        return false;
    }
    let mut in_string = false;
    let mut escaped = false;
    for ch in trimmed.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_string {
            match ch {
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '[' => *depth += 1,
            ']' => *depth = (*depth - 1).max(0),
            _ => {}
        }
    }
    true
}

#[cfg_attr(test, allow(dead_code))]
fn inner_type(mut ty: &str) -> &str {
    loop {
        ty = ty.trim().trim_end_matches(',').trim();
        let next = if let Some(inner) = ty.strip_prefix("::core::option::Option<") {
            inner.strip_suffix('>')
        } else if let Some(inner) = ty.strip_prefix("::prost::alloc::vec::Vec<") {
            inner.strip_suffix('>')
        } else if let Some(inner) = ty.strip_prefix("::prost::alloc::boxed::Box<") {
            inner.strip_suffix('>')
        } else {
            None
        };
        match next {
            Some(inner) => ty = inner,
            None => return ty,
        }
    }
}

struct Field {
    name: String,
    ty: String,
    tag: Option<u32>,
}

impl Field {
    fn payload(&self) -> &str {
        let ty = inner_type(&self.ty);
        ty.strip_prefix("super::").unwrap_or(ty)
    }
}

struct Schema {
    messages: BTreeMap<String, Vec<Field>>,
    order: Vec<String>,
    alternatives: Vec<Field>,
}

fn invalid() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "unexpected generated PostgreSQL message",
    )
}

// Read the generated declarations once for both location stripping and wire traversal.
// Prost may wrap a generic field or a oneof payload over several lines.
fn read_fields<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    oneof: bool,
) -> std::io::Result<Vec<Field>> {
    let mut fields = Vec::new();
    let mut decl = String::new();
    let mut attr_depth = 0;
    let mut depth = 0isize;
    let mut tag = None;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "}" && decl.is_empty() {
            return Ok(fields);
        }
        if trimmed.starts_with("#[prost(message,") {
            let (_, value) = trimmed.rsplit_once("tag = \"").ok_or_else(invalid)?;
            tag = Some(
                value
                    .strip_suffix("\")]")
                    .ok_or_else(invalid)?
                    .parse()
                    .map_err(|_| invalid())?,
            );
        }
        if advance_attr_depth(&mut attr_depth, trimmed)
            || trimmed.starts_with("//")
            || trimmed.is_empty()
        {
            continue;
        }
        for ch in trimmed.chars() {
            match ch {
                '<' | '(' => depth += 1,
                '>' | ')' => depth -= 1,
                _ => {}
            }
        }
        decl.push_str(trimmed);
        if depth != 0 || !decl.ends_with(',') {
            continue;
        }
        let item = decl.trim_end_matches(',');
        let (name, ty) = if oneof {
            item.strip_suffix(')')
                .and_then(|s| s.split_once('('))
                .ok_or_else(invalid)?
        } else {
            item.strip_prefix("pub ")
                .and_then(|s| s.split_once(':'))
                .ok_or_else(invalid)?
        };
        fields.push(Field {
            name: name.trim().to_owned(),
            ty: ty.trim().trim_end_matches(',').to_owned(),
            tag: tag.take(),
        });
        decl.clear();
    }
    Err(invalid())
}

fn schema(source: &str) -> std::io::Result<Schema> {
    let mut lines = source.lines();
    let mut messages = BTreeMap::new();
    let mut order = Vec::new();
    let mut alternatives = Vec::new();
    while let Some(line) = lines.next() {
        if let Some(rest) = line.strip_prefix("pub struct ") {
            let (name, fields) = if let Some(name) = rest.strip_suffix(" {}") {
                (name, Vec::new())
            } else {
                (
                    rest.strip_suffix(" {").ok_or_else(invalid)?,
                    read_fields(&mut lines, false)?,
                )
            };
            order.push(name.to_owned());
            messages.insert(name.to_owned(), fields);
        } else if line.trim() == "pub enum Node {" {
            alternatives = read_fields(&mut lines, true)?;
        }
    }
    if alternatives.is_empty()
        || !messages
            .get("Node")
            .is_some_and(|fields| fields.iter().any(|f| f.ty.contains("node::Node")))
        || messages.get("WindowDef").is_none_or(Vec::is_empty)
    {
        return Err(invalid());
    }
    Ok(Schema {
        messages,
        order,
        alternatives,
    })
}

#[cfg_attr(test, allow(dead_code))]
pub(crate) fn append_clear_locations(mut source: String) -> std::io::Result<String> {
    let schema = schema(&source)?;
    source.push('\n');
    let _ =
        writeln!(source, "impl crate::protobuf_oneof::ClearLocations for node::Node {{\n    fn clear_locations(&mut self) {{\n        match self {{");
    for field in &schema.alternatives {
        let variant = &field.name;
        let _ = writeln!(source, "            Self::{variant}(value) => crate::protobuf_oneof::ClearLocations::clear_locations(value),");
    }
    let _ = writeln!(source, "        }}\n    }}\n}}");
    for name in &schema.order {
        let fields = &schema.messages[name];
        let mut stmts = Vec::new();
        for Field {
            name: field, ty, ..
        } in fields
        {
            if matches!(
                field.as_str(),
                "location"
                    | "stmt_location"
                    | "stmt_len"
                    | "name_location"
                    | "list_start"
                    | "list_end"
                    | "rexpr_list_start"
                    | "rexpr_list_end"
            ) && ty == "i32"
            {
                stmts.push(format!("        self.{field} = 0;"));
            } else {
                let inner = inner_type(ty);
                if inner == "node::Node" || schema.messages.contains_key(inner) {
                    stmts.push(format!("        crate::protobuf_oneof::ClearLocations::clear_locations(&mut self.{field});"));
                }
            }
        }
        if stmts.is_empty() {
            let _ = writeln!(source, "impl crate::protobuf_oneof::ClearLocations for {name} {{\n    fn clear_locations(&mut self) {{}}\n}}");
        } else {
            let _ = writeln!(
                source,
                "impl crate::protobuf_oneof::ClearLocations for {name} {{\n    fn clear_locations(&mut self) {{\n{}\n    }}\n}}",
                stmts.join("\n")
            );
        }
    }

    source.push_str(
        "impl WindowDef {\n    pub fn strip_locations(&mut self) {\n        crate::protobuf_oneof::ClearLocations::clear_locations(self);\n    }\n}\nimpl Node {\n    pub fn strip_locations(&mut self) {\n        crate::protobuf_oneof::ClearLocations::clear_locations(self);\n    }\n}\n",
    );
    Ok(source)
}

// Removing terminal messages to a fixed point leaves exactly the messages that
// can reach a cycle, including direct recursive links such as SelectStmt.larg.
// Prost can decode the finite remainder without consuming the query's depth.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn tree_links(source: &str) -> std::io::Result<String> {
    let Schema {
        mut messages,
        alternatives,
        ..
    } = schema(source)?;
    messages.insert("Node".to_owned(), alternatives);
    let mut recursive: BTreeSet<_> = messages.keys().map(String::as_str).collect();
    loop {
        let previous = recursive.clone();
        recursive.retain(|name| {
            messages[*name]
                .iter()
                .any(|field| previous.contains(field.payload()))
        });
        if previous == recursive {
            break;
        }
    }
    let mut output = String::from("tree_messages! {\n");
    for name in &recursive {
        writeln!(output, "{name} {{").unwrap();
        for field in &messages[*name] {
            let payload = field.payload();
            if !recursive.contains(payload) {
                continue;
            }
            let tag = field.tag.ok_or_else(invalid)?;
            let storage = if *name == "Node" {
                "alternative"
            } else if field.ty.starts_with("::prost::alloc::vec::Vec<") {
                "repeated"
            } else if field.ty.starts_with("::core::option::Option<") {
                "optional"
            } else {
                return Err(invalid());
            };
            let boxed = if field.ty.contains("::boxed::Box<") {
                "boxed"
            } else {
                "inline"
            };
            writeln!(
                output,
                "    {tag} => {}: {storage} {boxed} {payload},",
                field.name
            )
            .unwrap();
        }
        output.push_str("}\n");
    }
    output.push_str("}\n");
    Ok(output)
}
