//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SELECT sublinks retain analyzed targets and the query level of each outer reference.

use super::{atom, invalid, list, Field, Node, Renderer, SQLError};
use crate::catalog::node_tree::select::{target_entries, SubLinkType};
use crate::catalog::query_layout::QueryLayout;

impl Renderer<'_> {
    pub(super) fn sublink(&self, link: &Node) -> Result<String, SQLError> {
        let (kind, query) = SubLinkType::read(link)?;
        if link.field("testexpr")? != &Field::Null || !list(link, "operName")?.is_empty() {
            return Err(invalid(
                "unexpected comparison in a scalar or EXISTS sublink",
            ));
        }
        let scope = super::ranges::QueryScope::new(query, self.scope, self.names)?;
        let child = Renderer {
            indent: if self.scope.is_some() {
                self.indent + 8
            } else {
                self.indent
            },
            scope: Some(&scope),
            ..*self
        };
        let select = child.select(query, kind, &scope)?;
        Ok(match kind {
            SubLinkType::Scalar => format!("({select})"),
            SubLinkType::Exists => format!("(EXISTS ({select}))"),
        })
    }

    fn select(
        &self,
        query: &Node,
        kind: SubLinkType,
        scope: &super::ranges::QueryScope<'_>,
    ) -> Result<String, SQLError> {
        let from = select_clauses(query, "stored SELECT")?;
        let layout = QueryLayout {
            indent: true,
            wrap: 0,
        };
        let mut text = String::from(" SELECT");
        let mut outputs = 0;
        for target in target_entries(query)? {
            let target = target?;
            let value = target.field("expr")?;
            let (mut expression, own_name) = match value {
                Field::Node(var) if var.kind == "VAR" => {
                    let (mut sql, name) = self.variable(var)?;
                    if var.integer("varattno")? == 0 {
                        sql.push_str("::");
                        sql.push_str(
                            &self
                                .names
                                .type_name(var.integer("vartype")?, var.integer("vartypmod")?)?,
                        );
                        (sql, None)
                    } else {
                        (sql, Some(name))
                    }
                }
                _ => (self.field(value, self.pretty)?, Some("?column?".into())),
            };
            QueryLayout::target_name(
                &mut expression,
                own_name.as_deref(),
                atom(target, "resname")?,
            );
            layout.projection(&mut text, &expression, outputs, self.indent);
            outputs += 1;
        }
        if kind == SubLinkType::Scalar && outputs != 1 {
            return Err(invalid("expected one scalar subquery target"));
        }
        for (index, source) in list(from, "fromlist")?.iter().enumerate() {
            let source = scope.source(source)?;
            if index == 0 {
                layout.clause(&mut text, "   FROM ", &source, self.indent);
            } else {
                layout.projection(&mut text, &source, index, self.indent);
            }
        }
        let filter = from.field("quals")?;
        if filter != &Field::Null {
            layout.clause(
                &mut text,
                "  WHERE ",
                &self.field(filter, self.pretty)?,
                self.indent,
            );
        }
        Ok(text)
    }
}

pub(super) fn select_clauses<'a>(query: &'a Node, context: &str) -> Result<&'a Node, SQLError> {
    for field in [
        "cteList",
        "groupClause",
        "groupingSets",
        "windowClause",
        "distinctClause",
        "sortClause",
        "rowMarks",
        "returningList",
    ] {
        if !list(query, field)?.is_empty() {
            return Err(invalid(format!("unsupported {field} in {context}")));
        }
    }
    for field in [
        "utilityStmt",
        "onConflict",
        "havingQual",
        "limitOffset",
        "limitCount",
        "setOperations",
    ] {
        if query.field(field)? != &Field::Null {
            return Err(invalid(format!("unsupported {field} in {context}")));
        }
    }
    let Field::Node(from) = query.field("jointree")? else {
        return Err(invalid(format!("expected FROMEXPR in {context}")));
    };
    if from.kind != "FROMEXPR" {
        return Err(invalid(format!("expected FROMEXPR in {context}")));
    }
    Ok(from)
}
