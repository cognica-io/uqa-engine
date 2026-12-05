//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SELECT-list wrapping and clause indentation shared by catalog definition renderers.

use std::fmt::Write as _;

#[derive(Clone, Copy)]
pub struct QueryLayout {
    pub indent: bool,
    pub wrap: i64,
}

impl QueryLayout {
    /// Print an analyzed target's label when its expression would produce a different name.
    pub fn target_name(expression: &mut String, own_name: Option<&str>, name: &str) {
        if own_name != Some(name) {
            write!(expression, " AS {}", crate::expr::quote_ident(name)).expect("writing a String");
        }
    }

    pub fn projection(&self, rendered: &mut String, expression: &str, index: usize, indent: usize) {
        if !self.indent {
            rendered.push_str(if index == 0 { " " } else { ", " });
            rendered.push_str(expression);
            return;
        }
        if expression.starts_with('\n') {
            if index > 0 {
                rendered.push(',');
            }
            rendered.push_str(expression);
            return;
        }
        if index == 0 {
            rendered.push(' ');
        } else {
            rendered.push(',');
            let current = rendered
                .rsplit('\n')
                .next()
                .unwrap_or(rendered)
                .chars()
                .count();
            let length = current + 1 + expression.chars().count();
            if self.wrap < 0
                || (self.wrap > 0
                    && i64::try_from(length).is_ok_and(|length| length <= self.wrap)
                    && !expression.contains('\n'))
            {
                rendered.push(' ');
            } else {
                rendered.push('\n');
                rendered.push_str(&" ".repeat(indent + 4));
            }
        }
        rendered.push_str(expression);
    }

    /// `appendContextKeyword`: a clause starts a new line indented by the keyword's column, or follows on the same line without `PRETTYFLAG_INDENT`.
    pub fn clause(&self, rendered: &mut String, keyword: &str, body: &str, indent: usize) {
        if self.indent {
            rendered.push('\n');
            rendered.push_str(&" ".repeat(indent));
            rendered.push_str(keyword);
        } else {
            rendered.push(' ');
            rendered.push_str(keyword.trim_start());
        }
        rendered.push_str(body);
    }
}

pub fn identifier_list(names: &[String]) -> String {
    names
        .iter()
        .map(|name| crate::expr::quote_ident(name))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn relation_alias(rendered: &mut String, alias: Option<&str>, columns: &[String]) {
    if let Some(alias) = alias {
        rendered.push(' ');
        rendered.push_str(&crate::expr::quote_ident(alias));
    }
    if !columns.is_empty() {
        rendered.push('(');
        rendered.push_str(&identifier_list(columns));
        rendered.push(')');
    }
}
