//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Query namespaces and catalog-visible relation names for view SQL.

use std::collections::HashSet;

use uqa_sql::ast::JoinKind;
use uqa_sql::catalog::query_layout::unique_name;
use uqa_sql::catalog::query_layout::{relation_alias, JoinQualification, JoinSource};
use uqa_sql::plan::{QueryPlan, SourcePlan};

use super::{query_columns, quote_ident, Column, Deparser, RelationIdentity, SQLError, Scope};

mod functions;
#[cfg(test)]
mod tests;

/// Names belong to a particular range entry, even when the input had
/// no SQL qualifier or an enclosing join hides the entry's columns.
pub(super) struct FromItem<'a> {
    source: &'a SourcePlan,
    alias: Option<String>,
    column_aliases: Vec<String>,
    inputs: Option<Box<JoinInputs<'a>>>,
}

struct JoinInputs<'a> {
    left: FromItem<'a>,
    right: FromItem<'a>,
    common: Vec<String>,
}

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
        self.layout_source(source, scope, &mut HashSet::new())
            .map(|(columns, _)| columns)
    }

    pub(super) fn add_source<'a>(
        &self,
        source: &'a SourcePlan,
        scope: &mut Scope,
    ) -> Result<FromItem<'a>, SQLError> {
        let mut used = scope
            .columns
            .iter()
            .chain(&scope.outer)
            .map(|column| column.rendered_qualifier.clone())
            .collect();
        let (columns, item) = self.layout_source(source, scope, &mut used)?;
        scope.columns.extend(columns);
        Ok(item)
    }

    fn layout_source<'a>(
        &self,
        source: &'a SourcePlan,
        scope: &Scope,
        used: &mut HashSet<String>,
    ) -> Result<(Vec<Column>, FromItem<'a>), SQLError> {
        let (names, declared, unaliased_table) = match source {
            SourcePlan::RetainedRows(_) => {
                return Err(SQLError::Internal(
                    "retained row source cannot be rendered as a view definition".into(),
                ))
            }
            SourcePlan::Table {
                name,
                alias,
                column_aliases,
                ..
            } => (
                self.table_columns(name, scope)?,
                column_aliases.as_slice(),
                alias
                    .is_none()
                    .then(|| {
                        RelationIdentity::parse_reference(name)
                            .map(|(_, local)| local)
                            .map_err(SQLError::Internal)
                    })
                    .transpose()?,
            ),
            SourcePlan::Subquery {
                body,
                column_aliases,
                ..
            } => (query_columns(body), column_aliases.as_slice(), None),
            SourcePlan::Values {
                rows,
                column_aliases,
                ..
            } => {
                let names = (1..=rows.first().map_or(0, Vec::len))
                    .map(|index| format!("column{index}"))
                    .collect();
                (names, column_aliases.as_slice(), None)
            }
            SourcePlan::Function { .. } | SourcePlan::FunctionGroup { .. } => {
                (self.range_columns(source)?.1, &[][..], None)
            }
            SourcePlan::Join { .. } => return self.layout_join(source, scope, used),
        };
        let rendered = unique_name(
            unaliased_table
                .as_deref()
                .unwrap_or_else(|| source.range_entry_name()),
            used,
        );
        let qualifier = source.visible_qualifier().unwrap_or_default();
        let columns = source_scope_columns(
            table_source_relation(source, scope),
            names,
            (qualifier.into(), rendered.clone()),
            declared,
        );
        let column_aliases = match source {
            SourcePlan::Function { .. } | SourcePlan::FunctionGroup { .. } => columns
                .iter()
                .map(|column| column.output_name().to_owned())
                .collect(),
            _ => output_aliases(&columns, declared),
        };
        let alias = (unaliased_table.as_ref() != Some(&rendered) || !column_aliases.is_empty())
            .then_some(rendered);
        Ok((
            columns,
            FromItem {
                source,
                alias,
                column_aliases,
                inputs: None,
            },
        ))
    }

    fn layout_join<'a>(
        &self,
        source: &'a SourcePlan,
        scope: &Scope,
        used: &mut HashSet<String>,
    ) -> Result<(Vec<Column>, FromItem<'a>), SQLError> {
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

        let (left_columns, left) = self.layout_source(left, scope, used)?;
        let (right_columns, right) = self.layout_source(right, scope, used)?;
        let common = using.as_ref().map_or_else(
            || {
                if *natural {
                    natural_columns(&left_columns, &right_columns)
                } else {
                    Vec::new()
                }
            },
            |using| using.columns.clone(),
        );
        let mut columns = merged_columns(&left_columns, &right_columns, &common, *kind);
        let inputs = Some(Box::new(JoinInputs {
            left,
            right,
            common,
        }));
        let mut item = FromItem {
            source,
            alias: None,
            column_aliases: Vec::new(),
            inputs,
        };
        if let Some(alias) = alias {
            let rendered = unique_name(alias, used);
            columns.retain(|column| !column.hidden);
            for (index, column) in columns.iter_mut().enumerate() {
                column.qualifier.clone_from(alias);
                column.rendered_qualifier.clone_from(&rendered);
                column.merged = None;
                column.range_relation = None;
                column.inherits_name = false;
                column.merged_expression = None;
                if let Some(name) = column_aliases.get(index) {
                    column.name.clone_from(name);
                }
            }
            assign_output_names(&mut columns);
            item.alias = Some(rendered);
            item.column_aliases = output_aliases(&columns, column_aliases);
        }
        Ok((columns, item))
    }

    pub(super) fn source(
        &self,
        item: &FromItem<'_>,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let mut rendered = match item.source {
            SourcePlan::RetainedRows(_) => {
                return Err(SQLError::Internal(
                    "retained row source cannot be rendered as a view definition".into(),
                ))
            }
            SourcePlan::Table {
                name,
                include_descendants,
                ..
            } => {
                let name = self.relation_name(name, scope)?;
                if *include_descendants {
                    name
                } else {
                    format!("ONLY {name}")
                }
            }
            SourcePlan::Subquery { body, lateral, .. } => format!(
                "{}({})",
                if *lateral { "LATERAL " } else { "" },
                self.query(body, &scope.named_child(), None)?
            ),
            SourcePlan::Values { lateral, rows, .. } => format!(
                "{}({}VALUES {})",
                if *lateral { "LATERAL " } else { "" },
                if self.indent { " " } else { "" },
                self.values(rows, scope, subqueries)?
            ),
            SourcePlan::Join { .. } => return self.join(item, scope, subqueries, false),
            SourcePlan::Function { .. } | SourcePlan::FunctionGroup { .. } => {
                return self.range_source(item, scope, subqueries)
            }
        };
        relation_alias(&mut rendered, item.alias.as_deref(), &item.column_aliases);
        Ok(rendered)
    }

    fn join(
        &self,
        item: &FromItem<'_>,
        scope: &Scope,
        subqueries: &[QueryPlan],
        right_operand: bool,
    ) -> Result<String, SQLError> {
        let SourcePlan::Join {
            comma,
            right,
            kind,
            on,
            using,
            lateral,
            natural,
            ..
        } = item.source
        else {
            unreachable!()
        };
        let inputs = item.inputs.as_ref().expect("a join has two inputs");
        let left_sql = self.source(&inputs.left, scope, subqueries)?;
        let right_sql = if matches!(right.as_ref(), SourcePlan::Join { comma: false, .. }) {
            self.join(&inputs.right, scope, subqueries, !*comma)?
        } else {
            self.source(&inputs.right, scope, subqueries)?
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
        let qualification = if let Some(condition) = &condition {
            JoinQualification::On(condition)
        } else if let Some(using) = using {
            JoinQualification::Using(&using.columns, using.alias.as_deref())
        } else if *natural && !inputs.common.is_empty() {
            JoinQualification::Using(&inputs.common, None)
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
                alias: item.alias.as_deref(),
                column_aliases: &item.column_aliases,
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
    base_relation: Option<String>,
    names: Vec<String>,
    (qualifier, rendered): (String, String),
    aliases: &[String],
) -> Vec<Column> {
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
            range_relation: base_relation.clone(),
            inherits_name: index >= aliases.len(),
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
        let label = unique_name(&column.name, &mut used);
        column.rendered_name = (label != column.name).then_some(label);
    }
}

fn output_aliases(columns: &[Column], declared: &[String]) -> Vec<String> {
    if columns.iter().any(|column| column.rendered_name.is_some()) {
        columns
            .iter()
            .map(|column| column.output_name().to_owned())
            .collect()
    } else {
        declared.to_vec()
    }
}

pub fn source_count(source: &SourcePlan) -> usize {
    match source {
        SourcePlan::Join { left, right, .. } => source_count(left) + source_count(right),
        _ => 1,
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
