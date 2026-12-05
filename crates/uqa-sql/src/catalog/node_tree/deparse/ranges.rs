//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Map each stored query's one-based range indexes to the current names of its relations and attributes.

use std::collections::HashSet;

use pg_query::protobuf::RteKind;

use super::{atom, invalid, list, ExpressionNames, Field, Node, RangeRelation, SQLError};
use crate::catalog::query_layout::relation_alias;
use crate::expr::quote_ident;

pub(super) struct QueryScope<'a> {
    pub(super) parent: Option<&'a Self>,
    ranges: Vec<Range>,
    pub(super) qualify: bool,
}

struct Range {
    relation: RangeRelation,
    alias: String,
    print_alias: bool,
    inherited: bool,
    print_columns: bool,
}

impl<'a> QueryScope<'a> {
    pub(super) fn new(
        query: &Node,
        parent: Option<&'a Self>,
        names: &dyn ExpressionNames,
    ) -> Result<Self, SQLError> {
        let entries = list(query, "rtable")?;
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
            aliases.extend(outer.ranges.iter().map(|range| range.alias.clone()));
        }
        for entry in entries {
            let Field::Node(entry) = entry else {
                return Err(invalid("invalid stored range table entry"));
            };
            if entry.kind != "RANGETBLENTRY" {
                return Err(invalid("expected a range table entry"));
            }
            let kind = entry.native_enum::<RteKind>("rtekind")?;
            if kind != RteKind::RteRelation {
                return Err(SQLError::Unsupported(format!(
                    "catalog range table entry {kind:?}"
                )));
            }
            scope.ranges.push(Range::read(entry, names, &mut aliases)?);
        }
        Ok(scope)
    }

    fn range(&self, index: i64) -> Result<&Range, SQLError> {
        usize::try_from(index)
            .ok()
            .and_then(|index| index.checked_sub(1))
            .and_then(|position| self.ranges.get(position))
            .ok_or_else(|| invalid("invalid range table index"))
    }

    /// SQL text and unqualified output name for a Var at this lexical level.
    pub(super) fn variable(
        &self,
        index: i64,
        number: i64,
        qualify: bool,
    ) -> Result<(String, String), SQLError> {
        let range = self.range(index)?;
        let alias = quote_ident(&range.alias);
        if number == 0 {
            return Ok((format!("{alias}.*"), range.alias.clone()));
        }
        let column = crate::schema::columns::system_attribute_name(number)
            .or_else(|| {
                range
                    .relation
                    .columns
                    .iter()
                    .find(|(slot, _)| i64::from(*slot) == number)
                    .map(|(_, name)| name.as_str())
            })
            .ok_or_else(|| invalid("invalid catalog attribute number"))?;
        let quoted = quote_ident(column);
        Ok((
            if qualify {
                format!("{alias}.{quoted}")
            } else {
                quoted
            },
            column.into(),
        ))
    }

    pub(super) fn source(&self, field: &Field) -> Result<String, SQLError> {
        let Field::Node(reference) = field else {
            return Err(invalid("invalid stored FROM item"));
        };
        if reference.kind != "RANGETBLREF" {
            return Err(SQLError::Unsupported(format!(
                "catalog FROM item {}",
                reference.kind
            )));
        }
        let range = self.range(reference.integer("rtindex")?)?;
        let mut text = String::new();
        if !range.inherited {
            text.push_str("ONLY ");
        }
        if !range.relation.visible {
            text.push_str(&quote_ident(&range.relation.identity.schema));
            text.push('.');
        }
        text.push_str(&quote_ident(&range.relation.identity.name));
        let columns = if range.print_columns {
            range
                .relation
                .columns
                .iter()
                .map(|(_, name)| name.clone())
                .collect()
        } else {
            Vec::new()
        };
        relation_alias(
            &mut text,
            range.print_alias.then_some(range.alias.as_str()),
            &columns,
        );
        Ok(text)
    }
}

impl Range {
    fn read(
        entry: &Node,
        names: &dyn ExpressionNames,
        used: &mut HashSet<String>,
    ) -> Result<Self, SQLError> {
        if entry.field("tablesample")? != &Field::Null {
            return Err(SQLError::Unsupported("catalog subquery TABLESAMPLE".into()));
        }
        let mut relation = names.range_relation(entry.integer("relid")?)?;
        let stored_alias = match entry.field("alias")? {
            Field::Null => None,
            Field::Node(alias) if alias.kind == "ALIAS" => Some(alias),
            _ => return Err(invalid("invalid stored relation alias")),
        };
        let base = stored_alias.map_or(Ok(relation.identity.name.as_str()), |alias| {
            atom(alias, "aliasname")
        })?;
        let alias = unique_name(base, used);
        let print_alias = stored_alias.is_some() || alias != relation.identity.name;
        let aliases = stored_alias.map_or(Ok(&[][..]), |alias| list(alias, "colnames"))?;
        let mut used_columns = HashSet::new();
        let mut print_columns = false;
        for (number, name) in &mut relation.columns {
            let slot = usize::try_from(i32::from(*number) - 1)
                .map_err(|_| invalid("invalid catalog attribute number"))?;
            let base = match aliases.get(slot) {
                None => name.as_str(),
                Some(Field::StringValue(value)) if !value.is_empty() => value,
                _ => return Err(invalid("invalid stored attribute alias")),
            };
            let chosen = unique_name(base, &mut used_columns);
            print_columns |= &chosen != name;
            *name = chosen;
        }
        Ok(Self {
            relation,
            alias,
            print_alias,
            print_columns,
            inherited: entry.boolean("inh")?,
        })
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
