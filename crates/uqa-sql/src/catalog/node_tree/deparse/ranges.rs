//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Map each stored query's one-based range indexes to the current names of its relations and attributes.

use std::collections::HashSet;

use pg_query::protobuf::{JoinType, RteKind};

use super::{atom, invalid, list, ExpressionNames, Field, Node, RangeRelation, Renderer, SQLError};
use crate::catalog::query_layout::{relation_alias, JoinQualification, JoinSource, QueryLayout};
use crate::expr::quote_ident;

mod columns;
use super::super::select::range_index;
use columns::{Columns, Names, Namespace};

pub(super) struct QueryScope<'a> {
    pub(super) parent: Option<&'a Self>,
    ranges: Vec<Range>,
    pub(super) qualify: bool,
}

enum Range {
    Relation(Table),
    Join(Join),
}

struct Join {
    alias: Option<String>,
    columns: Columns,
    merged: usize,
}

struct Table {
    relation: RangeRelation,
    alias: String,
    print_alias: bool,
    inherited: bool,
    columns: Columns,
}

impl<'a> QueryScope<'a> {
    pub(super) fn new(
        query: &Node,
        parent: Option<&'a Self>,
        names: &dyn ExpressionNames,
    ) -> Result<Self, SQLError> {
        let entries = list(query, "rtable")?
            .iter()
            .map(Field::as_node)
            .collect::<Result<Vec<_>, _>>()?;
        let naming = Namespace::read(&entries, query.field("jointree")?.as_node()?)?;
        let mut scope = Self {
            parent,
            ranges: Vec::with_capacity(entries.len()),
            qualify: parent.is_some() || names.enclosing_relation().is_some() || entries.len() > 1,
        };
        let mut aliases = HashSet::new();
        if let Some(name) = names.enclosing_relation() {
            aliases.insert(name.to_owned());
        }
        for outer in std::iter::successors(parent, |frame| frame.parent) {
            aliases.extend(
                outer
                    .ranges
                    .iter()
                    .filter_map(Range::name)
                    .map(str::to_owned),
            );
        }
        for (entry, choices) in entries.into_iter().zip(&naming.ranges) {
            if entry.kind != "RANGETBLENTRY" {
                return Err(invalid("expected a range table entry"));
            }
            let range = match entry.native_enum::<RteKind>("rtekind")? {
                RteKind::RteRelation => Range::Relation(Table::read(
                    entry,
                    names,
                    &mut aliases,
                    choices,
                    &naming.global,
                )?),
                RteKind::RteJoin => {
                    Range::Join(scope.read_join(entry, &mut aliases, choices, &naming.global)?)
                }
                kind => {
                    return Err(SQLError::Unsupported(format!(
                        "catalog range table entry {kind:?}"
                    )))
                }
            };
            scope.ranges.push(range);
        }
        Ok(scope)
    }

    fn range(&self, index: i64) -> Result<&Range, SQLError> {
        self.ranges
            .get(range_index(index)?)
            .ok_or_else(|| invalid("invalid range table index"))
    }

    fn read_join(
        &self,
        entry: &Node,
        used: &mut HashSet<String>,
        choices: &Names,
        global: &HashSet<String>,
    ) -> Result<Join, SQLError> {
        let alias = read_alias(entry, "alias")?
            .map(|alias| atom(alias, "aliasname").map(|name| unique_name(name, used)))
            .transpose()?;
        let (columns, merged) = Columns::join(entry, &self.ranges, choices, global)?;
        Ok(Join {
            alias,
            columns,
            merged,
        })
    }

    /// A reference through a join alias retains both the source attribute and its syntactic address.
    pub(super) fn variable(&self, var: &Node, qualify: bool) -> Result<(String, String), SQLError> {
        let syntax = var.integer("varnosyn")?;
        let (range, number) = if syntax > 0 && self.range(syntax)?.name().is_some() {
            (self.range(syntax)?, var.integer("varattnosyn")?)
        } else {
            (self.range(var.integer("varno")?)?, var.integer("varattno")?)
        };
        let alias = range.name();
        if number == 0 {
            let name = alias.ok_or_else(|| invalid("unnamed join whole row"))?;
            return Ok((format!("{}.*", quote_ident(name)), name.into()));
        }
        let column = range
            .column(number)
            .ok_or_else(|| invalid("invalid catalog attribute number"))?;
        let quoted = quote_ident(column);
        let sql = match alias {
            Some(name) if qualify => format!("{}.{quoted}", quote_ident(name)),
            _ => quoted,
        };
        Ok((sql, column.into()))
    }

    pub(super) fn source(
        &self,
        field: &Field,
        renderer: &Renderer<'_>,
        layout: QueryLayout,
        right_operand: bool,
    ) -> Result<String, SQLError> {
        let reference = field.as_node()?;
        let range = self.range(reference.integer("rtindex")?)?;
        match (reference.kind.as_str(), range) {
            ("RANGETBLREF", Range::Relation(table)) => Ok(table.sql()),
            ("JOINEXPR", Range::Join(join)) => {
                let left = self.source(reference.field("larg")?, renderer, layout, false)?;
                let right = self.source(reference.field("rarg")?, renderer, layout, true)?;
                let names;
                let condition;
                let qualification = if join.merged != 0 {
                    names = join.columns.merged_names(join.merged)?;
                    let alias = read_alias(reference, "join_using_alias")?
                        .map(|node| atom(node, "aliasname"))
                        .transpose()?;
                    JoinQualification::Using(&names, alias)
                } else if reference.field("quals")? != &Field::Null {
                    condition = renderer.field(reference.field("quals")?, renderer.pretty)?;
                    JoinQualification::On(&condition)
                } else {
                    JoinQualification::None
                };
                let kind = reference.native_enum::<JoinType>("jointype")?;
                let kind = crate::ast::JoinKind::from_node(
                    kind,
                    !matches!(qualification, JoinQualification::None),
                )
                .ok_or_else(|| invalid("unsupported stored join kind"))?;
                let columns = join.columns.printed();
                Ok(layout.join(
                    JoinSource {
                        kind,
                        left: &left,
                        right: &right,
                        lateral: false,
                        qualification,
                        alias: join.alias.as_deref(),
                        column_aliases: &columns,
                    },
                    renderer.indent,
                    renderer.pretty,
                    right_operand,
                ))
            }
            _ => Err(invalid("FROM item does not match its range table entry")),
        }
    }
}

impl Range {
    fn name(&self) -> Option<&str> {
        match self {
            Self::Relation(table) => Some(&table.alias),
            Self::Join(join) => join.alias.as_deref(),
        }
    }

    fn columns(&self) -> &Columns {
        match self {
            Self::Relation(table) => &table.columns,
            Self::Join(join) => &join.columns,
        }
    }

    fn column(&self, number: i64) -> Option<&str> {
        if matches!(self, Self::Relation(_)) && number < 0 {
            return crate::schema::columns::system_attribute_name(number);
        }
        self.columns().stored(number)
    }
}

impl Table {
    fn sql(&self) -> String {
        let mut text = String::new();
        if !self.inherited {
            text.push_str("ONLY ");
        }
        if !self.relation.visible {
            text.push_str(&quote_ident(&self.relation.identity.schema));
            text.push('.');
        }
        text.push_str(&quote_ident(&self.relation.identity.name));
        let columns = self.columns.printed();
        relation_alias(
            &mut text,
            (self.print_alias || !columns.is_empty()).then_some(self.alias.as_str()),
            &columns,
        );
        text
    }
    fn read(
        entry: &Node,
        names: &dyn ExpressionNames,
        used: &mut HashSet<String>,
        choices: &Names,
        global: &HashSet<String>,
    ) -> Result<Self, SQLError> {
        if entry.field("tablesample")? != &Field::Null {
            return Err(SQLError::Unsupported("catalog subquery TABLESAMPLE".into()));
        }
        let relation = names.range_relation(entry.integer("relid")?)?;
        let stored_alias = read_alias(entry, "alias")?;
        let base = stored_alias.map_or(Ok(relation.identity.name.as_str()), |alias| {
            atom(alias, "aliasname")
        })?;
        let alias = unique_name(base, used);
        let print_alias = stored_alias.is_some() || alias != relation.identity.name;
        let aliases = stored_alias.map_or(Ok(&[][..]), |alias| list(alias, "colnames"))?;
        let columns = Columns::table(entry, &relation.columns, aliases, choices, global)?;
        Ok(Self {
            relation,
            alias,
            print_alias,
            columns,
            inherited: entry.boolean("inh")?,
        })
    }
}

fn read_alias<'a>(node: &'a Node, field: &str) -> Result<Option<&'a Node>, SQLError> {
    match node.field(field)? {
        Field::Null => Ok(None),
        Field::Node(alias) if alias.kind == "ALIAS" => Ok(Some(alias)),
        _ => Err(invalid("invalid stored range alias")),
    }
}

fn string_value(field: &Field) -> Result<&str, SQLError> {
    match field {
        Field::StringValue(name) => Ok(name),
        _ => Err(invalid("invalid stored column name")),
    }
}

fn unique_name(base: &str, used: &mut HashSet<String>) -> String {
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
