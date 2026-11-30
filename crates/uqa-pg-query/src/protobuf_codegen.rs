//! Deterministic postprocessing of Prost's generated PostgreSQL Node oneof and AST location stripping.

use std::collections::BTreeSet;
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

#[cfg_attr(test, allow(dead_code))]
pub(crate) fn append_clear_locations(mut source: String) -> std::io::Result<String> {
    let mut structs = Vec::<(String, Vec<(String, String)>)>::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        if let Some(rest) = lines[i].strip_prefix("pub struct ") {
            if let Some(name) = rest.strip_suffix(" {}") {
                structs.push((name.to_owned(), Vec::new()));
            } else if let Some(name) = rest.strip_suffix(" {") {
                let mut fields = Vec::new();
                let mut decl = String::new();
                let mut attr_depth = 0isize;
                let mut generic_depth = 0isize;
                i += 1;
                while i < lines.len() && lines[i] != "}" {
                    let trimmed = lines[i].trim();
                    if !advance_attr_depth(&mut attr_depth, trimmed)
                        && !trimmed.starts_with('#')
                        && !trimmed.starts_with("//")
                    {
                        for ch in trimmed.chars() {
                            match ch {
                                '<' => generic_depth += 1,
                                '>' => generic_depth = (generic_depth - 1).max(0),
                                _ => {}
                            }
                        }
                        decl.push(' ');
                        decl.push_str(trimmed);
                        if generic_depth == 0 && decl.ends_with(',') {
                            if let Some((left, right)) = decl.trim_end_matches(',').split_once(':')
                            {
                                if let Some(field) = left.trim().strip_prefix("pub ") {
                                    fields.push((field.trim().to_owned(), right.trim().to_owned()));
                                }
                            }
                            decl.clear();
                        }
                    }
                    i += 1;
                }
                if !decl.trim().is_empty() {
                    if let Some((left, right)) = decl.trim().trim_end_matches(',').split_once(':') {
                        if let Some(field) = left.trim().strip_prefix("pub ") {
                            fields.push((field.trim().to_owned(), right.trim().to_owned()));
                        }
                    }
                }
                structs.push((name.to_owned(), fields));
            }
        }
        i += 1;
    }

    let module = "pub mod node {\n";
    let node_start = source.find(module).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "missing node module")
    })?;
    let node_end = node_start
        + source[node_start..].find("\n}\n").ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "unterminated node module")
        })?;
    let node_body = &source[node_start..node_end];
    let mut node_variants = Vec::new();
    let mut node_attr_depth = 0isize;
    for line in node_body.lines() {
        let trimmed = line.trim();
        if !advance_attr_depth(&mut node_attr_depth, trimmed)
            && !trimmed.starts_with('#')
            && !trimmed.starts_with("pub ")
            && !trimmed.starts_with('}')
        {
            if let Some(paren) = trimmed.find('(') {
                let variant = trimmed[..paren].trim();
                if !variant.is_empty()
                    && variant
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                {
                    node_variants.push(variant.to_owned());
                }
            }
        }
    }

    let top_structs: BTreeSet<String> = structs.iter().map(|(name, _)| name.clone()).collect();
    let has_window_def = structs
        .iter()
        .any(|(name, fields)| name == "WindowDef" && !fields.is_empty());
    let has_node_field = structs
        .iter()
        .any(|(name, fields)| name == "Node" && fields.iter().any(|(field, _)| field == "node"));
    if !has_window_def || !has_node_field || node_variants.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "missing expected WindowDef, Node.node field, or variants in generated protobuf",
        ));
    }

    source.push('\n');
    let _ =
        writeln!(source, "impl crate::protobuf_oneof::ClearLocations for node::Node {{\n    fn clear_locations(&mut self) {{\n        match self {{");
    for variant in &node_variants {
        let _ = writeln!(source, "            Self::{variant}(value) => crate::protobuf_oneof::ClearLocations::clear_locations(value),");
    }
    let _ = writeln!(source, "        }}\n    }}\n}}");
    for (name, fields) in &structs {
        let mut stmts = Vec::new();
        for (field, ty) in fields {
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
                if inner == "node::Node" || top_structs.contains(inner) {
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
