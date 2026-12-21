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

pub enum JoinQualification<'a> {
    None,
    On(&'a str),
    Using(&'a [String], Option<&'a str>),
}

pub struct JoinSource<'a> {
    pub kind: crate::ast::JoinKind,
    pub left: &'a str,
    pub right: &'a str,
    pub lateral: bool,
    pub qualification: JoinQualification<'a>,
    pub alias: Option<&'a str>,
    pub column_aliases: &'a [String],
}

impl QueryLayout {
    /// Render an analyzed join. The right operand of another join needs parentheses to retain its association.
    pub fn join(
        &self,
        source: JoinSource<'_>,
        indent: usize,
        pretty: bool,
        right_operand: bool,
    ) -> String {
        use crate::ast::JoinKind;
        let keyword = source
            .kind
            .sql_keyword(!matches!(source.qualification, JoinQualification::None));
        let mut sql = source.left.to_owned();
        if self.indent {
            sql.push('\n');
            sql.push_str(&" ".repeat(indent + 5));
        } else {
            sql.push(' ');
        }
        sql.push_str(keyword);
        sql.push(' ');
        if source.lateral {
            sql.push_str("LATERAL ");
        }
        sql.push_str(source.right);
        match source.qualification {
            JoinQualification::On(condition) if pretty => {
                write!(sql, " ON {condition}").expect("writing to a String");
            }
            JoinQualification::On(condition) => {
                write!(sql, " ON ({condition})").expect("writing to a String");
            }
            JoinQualification::Using(columns, alias) => {
                write!(sql, " USING ({})", identifier_list(columns)).expect("writing to a String");
                if let Some(alias) = alias {
                    write!(sql, " AS {}", crate::expr::quote_ident(alias))
                        .expect("writing to a String");
                }
            }
            JoinQualification::None => {
                if matches!(
                    source.kind,
                    JoinKind::Left | JoinKind::Right | JoinKind::Full
                ) {
                    sql.push_str(" ON TRUE");
                }
            }
        }
        if !pretty || right_operand || source.alias.is_some() {
            sql = format!("({sql})");
        }
        relation_alias(&mut sql, source.alias, source.column_aliases);
        sql
    }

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

/// Choose a distinct range or attribute name using SQL identifier byte limits.
pub fn unique_name<S: std::hash::BuildHasher>(
    base: &str,
    used: &mut std::collections::HashSet<String, S>,
) -> String {
    if used.insert(base.to_owned()) {
        return base.to_owned();
    }
    for index in 1_u64.. {
        let suffix = format!("_{index}");
        let name = format!(
            "{}{suffix}",
            crate::catalog::name::prefix(base, suffix.len())
        );
        if used.insert(name.clone()) {
            return name;
        }
    }
    unreachable!("the number of range names is bounded by addressable memory")
}
