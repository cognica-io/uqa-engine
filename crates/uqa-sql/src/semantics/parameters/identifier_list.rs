//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Identifier lists in parameter values, such as `search_path`, split as `PostgreSQL`'s `SplitIdentifierString` does.

use crate::lexical::is_c_space;

/// Split `text` into identifiers separated by `separator`: a double-quoted name keeps its case and collapses doubled quotes, an unquoted name runs to the separator or white space and is downcased, and every name is truncated to the length of an identifier. An empty or blank text is an empty list; `None` for invalid list syntax.
pub fn split_identifier_list(text: &str, separator: u8) -> Option<Vec<String>> {
    let bytes = text.as_bytes();
    let mut index = skip_space(bytes, 0);
    let mut names = Vec::new();
    if index == bytes.len() {
        return Some(names);
    }
    loop {
        let mut name = if bytes.get(index) == Some(&b'"') {
            let mut name = Vec::new();
            index += 1;
            loop {
                let quote = index + bytes[index..].iter().position(|byte| *byte == b'"')?;
                name.extend_from_slice(&bytes[index..quote]);
                if bytes.get(quote + 1) == Some(&b'"') {
                    name.push(b'"');
                    index = quote + 2;
                } else {
                    index = quote + 1;
                    break;
                }
            }
            String::from_utf8(name).expect("split at ASCII quotes")
        } else {
            let start = index;
            while index < bytes.len() && bytes[index] != separator && !is_c_space(bytes[index]) {
                index += 1;
            }
            if index == start {
                return None;
            }
            text[start..index].to_ascii_lowercase()
        };
        index = skip_space(bytes, index);
        let done = match bytes.get(index) {
            Some(byte) if *byte == separator => {
                index = skip_space(bytes, index + 1);
                false
            }
            None => true,
            Some(_) => return None,
        };
        name.truncate(crate::catalog::name::prefix(&name, 0).len());
        names.push(name);
        if done {
            return Some(names);
        }
    }
}

fn skip_space(bytes: &[u8], mut index: usize) -> usize {
    while bytes.get(index).copied().is_some_and(is_c_space) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests;
