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
        let child = Self {
            indent: if self.query_depth == 0 {
                self.indent
            } else {
                self.indent + 8
            },
            query_depth: self.query_depth + 1,
            ..*self
        };
        let select = child.select(query, kind)?;
        Ok(match kind {
            SubLinkType::Scalar => format!("({select})"),
            SubLinkType::Exists => format!("(EXISTS ({select}))"),
        })
    }

    fn select(&self, query: &Node, kind: SubLinkType) -> Result<String, SQLError> {
        let from = select_clauses(query, "stored SELECT")?;
        if !list(query, "rtable")?.is_empty() || !list(from, "fromlist")?.is_empty() {
            return Err(SQLError::Unsupported("catalog subquery range table".into()));
        }
        let layout = QueryLayout {
            indent: true,
            wrap: 0,
        };
        let mut text = String::from(" SELECT");
        let mut outputs = 0;
        for target in target_entries(query)? {
            let target = target?;
            let value = target.field("expr")?;
            let mut expression = self.field(value, self.pretty)?;
            let own_name = match value {
                Field::Node(var) if var.kind == "VAR" && var.integer("varattno")? != 0 => {
                    self.column_name(var.integer("varattno")?)?
                }
                _ => "?column?".into(),
            };
            QueryLayout::target_name(&mut expression, Some(&own_name), atom(target, "resname")?);
            layout.projection(&mut text, &expression, outputs, self.indent);
            outputs += 1;
        }
        if kind == SubLinkType::Scalar && outputs != 1 {
            return Err(invalid("expected one scalar subquery target"));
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
