//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Query namespaces and catalog-visible relation names for view SQL.

use uqa_sql::ast::JoinKind;
use uqa_sql::catalog::query_layout::{relation_alias, JoinQualification, JoinSource};
use uqa_sql::plan::{QueryPlan, SourcePlan};

use super::{query_columns, quote_ident, Column, Deparser, RelationIdentity, SQLError, Scope};

mod functions;
#[cfg(test)]
mod tests;

impl Deparser<'_> {
    pub fn relation_name(&self, name: &str, scope: &Scope) -> Result<String, SQLError> {
        let (schema, local) =
            RelationIdentity::parse_reference(name).map_err(SQLError::Internal)?;
        let Some(schema) = schema else {
            return Ok(quote_ident(&local));
        };
        let identity = RelationIdentity::new(schema, local);
        let visible = self.catalog.relation_is_visible(&self.dynamic, &identity)?;
        let local = quote_ident(&identity.name);
        if visible && !scope.ctes.contains_key(&identity.name) {
            Ok(local)
        } else {
            Ok(format!("{}.{local}", quote_ident(&identity.schema)))
        }
    }

    pub fn table_columns(&self, name: &str, scope: &Scope) -> Result<Vec<String>, SQLError> {
        if let Some(columns) = cte_source_columns(scope, name) {
            return Ok(columns.clone());
        }
        if let Some(table) = self.catalog.table_resolved(&self.bound, name)? {
            return Ok(table
                .columns
                .iter()
                .map(|column| column.name.clone())
                .collect());
        }
        if let Some(view) = self.catalog.view_resolved(&self.bound, name)? {
            return Ok(view
                .output_columns
                .clone()
                .unwrap_or_else(|| query_columns(&view.query)));
        }
        if let Some(table) = self.catalog.foreign_table_resolved(&self.bound, name)? {
            return Ok(table
                .columns
                .iter()
                .map(|column| column.name.clone())
                .collect());
        }
        if let Some(columns) =
            super::super::virtual_relation_schema(self.catalog, &self.bound, name)?
        {
            return Ok(columns.into_iter().map(|(name, _)| name).collect());
        }
        Err(SQLError::Internal(format!(
            "view definition has no source schema for {name}"
        )))
    }

    pub fn source_columns(
        &self,
        source: &SourcePlan,
        scope: &Scope,
    ) -> Result<Vec<Column>, SQLError> {
        let (names, qualifier, rendered, aliases) = match source {
            SourcePlan::RetainedRows(_) => {
                return Err(SQLError::Internal(
                    "retained row source cannot be rendered as a view definition".into(),
                ))
            }
            SourcePlan::Table {
                name,
                qualifier,
                alias,
                column_aliases,
                ..
            } => {
                let local = RelationIdentity::parse_reference(name)
                    .map_err(SQLError::Internal)?
                    .1;
                (
                    self.table_columns(name, scope)?,
                    alias.as_ref().unwrap_or(qualifier).clone(),
                    alias.clone().unwrap_or(local),
                    column_aliases,
                )
            }
            SourcePlan::Subquery {
                body,
                alias,
                column_aliases,
                ..
            } => {
                let alias = alias.clone().unwrap_or_else(|| "unnamed_subquery".into());
                (query_columns(body), alias.clone(), alias, column_aliases)
            }
            SourcePlan::Values {
                rows,
                alias,
                column_aliases,
                ..
            } => {
                let alias = alias.clone().unwrap_or_else(|| "\"*VALUES*\"".into());
                let names = (1..=rows.first().map_or(0, Vec::len))
                    .map(|index| format!("column{index}"))
                    .collect();
                (names, alias.clone(), alias, column_aliases)
            }
            SourcePlan::Function { .. } | SourcePlan::FunctionGroup { .. } => {
                let (qualifier, names) = self.range_columns(source)?;
                return Ok(source_scope_columns(
                    source,
                    scope,
                    names,
                    (qualifier.into(), qualifier.into()),
                    &[],
                ));
            }
            SourcePlan::Join { .. } => return self.join_columns(source, scope),
        };
        Ok(source_scope_columns(
            source,
            scope,
            names,
            (qualifier, rendered),
            aliases,
        ))
    }

    fn join_columns(&self, source: &SourcePlan, scope: &Scope) -> Result<Vec<Column>, SQLError> {
        let SourcePlan::Join {
            left,
            right,
            kind,
            using,
            natural,
            alias,
            column_aliases,
            ..
        } = source
        else {
            unreachable!()
        };

        let left = self.source_columns(left, scope)?;
        let right = self.source_columns(right, scope)?;
        let using = using.as_ref().map_or_else(
            || {
                if *natural {
                    natural_columns(&left, &right)
                } else {
                    Vec::new()
                }
            },
            |using| using.columns.clone(),
        );
        let mut columns = merged_columns(&left, &right, &using, *kind);
        if let Some(alias) = alias {
            for (index, column) in columns.iter_mut().enumerate() {
                column.qualifier.clone_from(alias);
                column.rendered_qualifier.clone_from(alias);
                column.merged = None;
                column.relation = None;
                column.merged_expression = None;
                if let Some(name) = column_aliases.get(index) {
                    column.name.clone_from(name);
                }
            }
            assign_output_names(&mut columns);
        }
        Ok(columns)
    }

    pub fn source(
        &self,
        source: &SourcePlan,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        match source {
            SourcePlan::RetainedRows(_) => Err(SQLError::Internal(
                "retained row source cannot be rendered as a view definition".into(),
            )),
            SourcePlan::Table {
                name,
                alias,
                column_aliases,
                include_descendants,
                ..
            } => {
                let mut rendered = self.relation_name(name, scope)?;
                if !include_descendants {
                    rendered = format!("ONLY {rendered}");
                }
                relation_alias(
                    &mut rendered,
                    alias.as_deref(),
                    &output_aliases(scope, alias.as_deref(), column_aliases),
                );
                Ok(rendered)
            }
            SourcePlan::Subquery {
                body,
                alias,
                column_aliases,
                lateral,
                ..
            } => {
                let mut rendered = format!(
                    "{}({})",
                    if *lateral { "LATERAL " } else { "" },
                    self.query(body, &scope.named_child(), None)?
                );
                relation_alias(
                    &mut rendered,
                    alias.as_deref(),
                    &output_aliases(scope, alias.as_deref(), column_aliases),
                );
                Ok(rendered)
            }
            SourcePlan::Values {
                lateral,
                rows,
                alias,
                column_aliases,
                ..
            } => {
                let mut rendered = format!(
                    "{}({}VALUES {})",
                    if *lateral { "LATERAL " } else { "" },
                    if self.indent { " " } else { "" },
                    self.values(rows, scope, subqueries)?
                );
                relation_alias(
                    &mut rendered,
                    alias.as_deref(),
                    &output_aliases(scope, alias.as_deref(), column_aliases),
                );
                Ok(rendered)
            }
            SourcePlan::Join { .. } => self.join(source, scope, subqueries, false),
            SourcePlan::Function { .. } | SourcePlan::FunctionGroup { .. } => {
                self.range_source(source, scope, subqueries)
            }
        }
    }

    fn join(
        &self,
        source: &SourcePlan,
        scope: &Scope,
        subqueries: &[QueryPlan],
        right_operand: bool,
    ) -> Result<String, SQLError> {
        let SourcePlan::Join {
            comma,
            left,
            right,
            kind,
            on,
            using,
            alias,
            column_aliases,
            lateral,
            natural,
            ..
        } = source
        else {
            unreachable!()
        };
        let left_sql = self.source(left, scope, subqueries)?;
        let right_sql = if matches!(right.as_ref(), SourcePlan::Join { comma: false, .. }) {
            self.join(right, scope, subqueries, !*comma)?
        } else {
            self.source(right, scope, subqueries)?
        };
        let lateral = *lateral && !right.is_explicitly_lateral();
        if *comma {
            let lateral = if lateral { "LATERAL " } else { "" };
            return Ok(if self.indent {
                format!(
                    "{left_sql},\n{}    {lateral}{right_sql}",
                    " ".repeat(scope.indent)
                )
            } else {
                format!("{left_sql}, {lateral}{right_sql}")
            });
        }
        let condition = on
            .as_ref()
            .map(|on| self.expression(on, scope, subqueries))
            .transpose()?;
        let common;
        let qualification = if let Some(condition) = &condition {
            JoinQualification::On(condition)
        } else if let Some(using) = using {
            JoinQualification::Using(&using.columns, using.alias.as_deref())
        } else if *natural {
            common = natural_columns(
                &self.source_columns(left, scope)?,
                &self.source_columns(right, scope)?,
            );
            if common.is_empty() {
                JoinQualification::None
            } else {
                JoinQualification::Using(&common, None)
            }
        } else {
            JoinQualification::None
        };
        Ok(self.query_layout().join(
            JoinSource {
                kind: *kind,
                left: &left_sql,
                right: &right_sql,
                lateral,
                qualification,
                alias: alias.as_deref(),
                column_aliases: &output_aliases(scope, alias.as_deref(), column_aliases),
            },
            scope.indent,
            self.pretty,
            right_operand,
        ))
    }
}

fn natural_columns(left: &[Column], right: &[Column]) -> Vec<String> {
    left.iter()
        .filter(|column| right.iter().any(|other| column.name == other.name))
        .map(|column| column.name.clone())
        .collect()
}

fn merged_columns(
    left: &[Column],
    right: &[Column],
    using: &[String],
    kind: JoinKind,
) -> Vec<Column> {
    let mut columns = Vec::new();
    for name in using {
        let Some(left) = left.iter().find(|column| column.name == *name) else {
            continue;
        };
        let Some(right) = right.iter().find(|column| column.name == *name) else {
            continue;
        };
        let mut column = if kind == JoinKind::Right {
            right.clone()
        } else {
            left.clone()
        };
        if kind == JoinKind::Full {
            column.merged = Some(quote_ident(name));
            column.merged_expression = Some(uqa_sql::ir::ScalarExpr::Func {
                order_syntax: uqa_sql::ast::FunctionOrderSyntax::Ordinary,
                name: "coalesce".into(),
                binding: None,
                args: vec![
                    uqa_sql::ir::ScalarExpr::qualified_column(&left.qualifier, name),
                    uqa_sql::ir::ScalarExpr::qualified_column(&right.qualifier, name),
                ],
                distinct: false,
                order_by: Vec::new(),
                filter: None,
            });
        }
        columns.push(column);
    }
    columns.extend(
        left.iter()
            .chain(right)
            .filter(|column| !using.contains(&column.name))
            .cloned(),
    );
    // Each input keeps its own columns in order for qualified references and `input.*`, including its copy of a merged USING column.
    if !using.is_empty() {
        columns.extend(left.iter().chain(right).map(|column| Column {
            hidden: true,
            ..column.clone()
        }));
    }
    columns
}

/// The columns of one `FROM` item under its qualifier, renamed by its column aliases.
fn source_scope_columns(
    source: &SourcePlan,
    scope: &Scope,
    names: Vec<String>,
    (qualifier, rendered): (String, String),
    aliases: &[String],
) -> Vec<Column> {
    let base_relation = table_source_relation(source, scope);
    let mut columns: Vec<_> = names
        .into_iter()
        .enumerate()
        .map(|(index, name)| Column {
            base: base_relation
                .as_ref()
                .map(|relation| (relation.clone(), name.clone())),
            name: aliases.get(index).cloned().unwrap_or(name),
            rendered_name: None,
            qualifier: qualifier.clone(),
            rendered_qualifier: rendered.clone(),
            merged: None,
            relation: column_relation(source, scope, index, aliases.len()),
            merged_expression: None,
            hidden: false,
        })
        .collect();
    assign_output_names(&mut columns);
    columns
}

fn assign_output_names(columns: &mut [Column]) {
    let mut used = std::collections::HashSet::with_capacity(columns.len());
    for column in columns {
        let label = uqa_sql::catalog::query_layout::unique_name(&column.name, &mut used);
        column.rendered_name = (label != column.name).then_some(label);
    }
}

fn output_aliases<'a>(
    scope: &Scope,
    qualifier: Option<&str>,
    declared: &'a [String],
) -> std::borrow::Cow<'a, [String]> {
    let columns = scope
        .columns
        .iter()
        .filter(|column| !column.hidden && Some(column.qualifier.as_str()) == qualifier);
    if columns.clone().any(|column| column.rendered_name.is_some()) {
        std::borrow::Cow::Owned(
            columns
                .map(|column| column.output_name().to_owned())
                .collect(),
        )
    } else {
        std::borrow::Cow::Borrowed(declared)
    }
}

pub fn source_count(source: &SourcePlan) -> usize {
    match source {
        SourcePlan::Join { left, right, .. } => source_count(left) + source_count(right),
        _ => 1,
    }
}

fn column_relation(
    source: &SourcePlan,
    scope: &Scope,
    index: usize,
    alias_count: usize,
) -> Option<String> {
    match source {
        SourcePlan::Table { name, .. }
            if index >= alias_count && cte_source_columns(scope, name).is_none() =>
        {
            Some(name.clone())
        }
        _ => None,
    }
}

/// The relation a table source reads, unless the name refers to a CTE.
fn table_source_relation(source: &SourcePlan, scope: &Scope) -> Option<String> {
    match source {
        SourcePlan::Table { name, .. } if cte_source_columns(scope, name).is_none() => {
            Some(name.clone())
        }
        _ => None,
    }
}

pub(super) fn cte_source_columns<'a>(scope: &'a Scope, name: &str) -> Option<&'a Vec<String>> {
    let (schema, local) = RelationIdentity::parse_reference(name).ok()?;
    if schema.is_some() {
        return None;
    }
    scope.ctes.get(&local)
}
