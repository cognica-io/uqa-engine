//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read the existing catalog JSON one query owner at a time. A query may own
//! children through its CTEs, set inputs, derived tables and local scalar arena.
//! Preserve field order and duplicate-field checks when decoding a single owner.

use super::Role;
use crate::plan::{retirement::empty_query, QueryChildSlot, QueryPlan, RelationalPlan, SourcePlan};
use serde::de::Error as _;
use serde_json::Error;
use uqa_core::{
    json::{JSONReader, JSONToken},
    memory::ProductionControl,
};

#[derive(Clone, Copy)]
pub(super) enum Side {
    Left,
    Right,
}

impl Side {
    pub(super) fn parse(key: &str) -> Option<Self> {
        match key {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
}

enum Destination {
    Query(QueryChildSlot),
    Source(Vec<Side>),
}

impl Destination {
    fn select(path: &[Container]) -> Result<Self, Error> {
        let invalid = || Error::custom("missing stored query owner");
        let parent = path.last().ok_or_else(invalid)?;
        let index = |container: &Container| container.next.checked_sub(1).ok_or_else(invalid);
        let slot = match parent.role {
            Role::CTE => {
                let list = path.iter().rev().nth(1).ok_or_else(invalid)?;
                QueryChildSlot::CTE(index(list)?)
            }
            Role::SetOperation => match parent.side.ok_or_else(invalid)? {
                Side::Left => QueryChildSlot::Left,
                Side::Right => QueryChildSlot::Right,
            },
            Role::List(&Role::Query) => QueryChildSlot::Subquery(index(parent)?),
            Role::Subquery => {
                let mut branches = path
                    .iter()
                    .rev()
                    .take_while(|frame| frame.role != Role::Query)
                    .filter(|frame| frame.role == Role::Join)
                    .map(|frame| frame.side.ok_or_else(invalid))
                    .collect::<Result<Vec<_>, _>>()?;
                branches.reverse();
                return Ok(Self::Source(branches));
            }
            _ => return Err(invalid()),
        };
        Ok(Self::Query(slot))
    }

    fn resolve(self, query: &mut QueryPlan) -> Option<&mut QueryPlan> {
        match self {
            Self::Query(slot) => slot.get_mut(query),
            Self::Source(branches) => {
                let RelationalPlan::QueryBlock(block) = &mut query.root else {
                    return None;
                };
                let mut source = block.from.as_mut()?;
                for branch in branches {
                    let SourcePlan::Join { left, right, .. } = source else {
                        return None;
                    };
                    source = match branch {
                        Side::Left => left,
                        Side::Right => right,
                    };
                }
                let SourcePlan::Subquery { body, .. } = source else {
                    return None;
                };
                Some(body)
            }
        }
    }
}

struct Container {
    role: Role,
    field: Role,
    next: usize,
    side: Option<Side>,
}

impl Container {
    fn value(&mut self) -> Role {
        if let Role::List(element) = self.role {
            self.next += 1;
            *element
        } else {
            self.field
        }
    }
}

#[derive(Default)]
struct Layer {
    start: usize,
    cursor: usize,
    local: String,
    children: Vec<(Destination, QueryPlan)>,
}

impl Layer {
    fn read(mut self, text: &str, end: usize) -> Result<QueryPlan, Error> {
        let mut query = if self.children.is_empty() {
            serde_json::from_str(&text[self.start..end])?
        } else {
            self.local.push_str(&text[self.cursor..end]);
            serde_json::from_str(&self.local)?
        };
        for (slot, child) in self.children {
            let destination = slot
                .resolve(&mut query)
                .ok_or_else(|| Error::custom("invalid stored query child position"))?;
            *destination = child;
        }
        Ok(query)
    }
}

pub(crate) fn read_stored_query(text: &str) -> Result<QueryPlan, Error> {
    let mut reader = JSONReader::with_control(text, &ProductionControl::uncontrolled());
    let mut path: Vec<Container> = Vec::new();
    let mut parents = Vec::new();
    let mut layer = Layer::default();
    let mut vacant = String::new();
    while let Some(event) = reader.next_event().map_err(Error::custom)? {
        match event.token {
            JSONToken::Key(key) => {
                let parent = path
                    .last_mut()
                    .ok_or_else(|| Error::custom("missing stored object"))?;
                if !matches!(
                    parent.role,
                    Role::Query
                        | Role::CTE
                        | Role::SetOperation
                        | Role::Values
                        | Role::Block
                        | Role::Relational
                        | Role::Join
                        | Role::Subquery
                        | Role::Source
                ) {
                    continue;
                }
                let key = uqa_core::json::decode_json_string_with_control(
                    key,
                    &ProductionControl::uncontrolled(),
                )
                .map_err(Error::custom)?;
                parent.field = parent.role.field(&key);
                if matches!(parent.role, Role::Join | Role::SetOperation) {
                    parent.side = Side::parse(&key);
                }
            }
            JSONToken::EndObject | JSONToken::EndArray => {
                let done = path
                    .pop()
                    .ok_or_else(|| Error::custom("missing stored container"))?;
                if done.role == Role::Query && !path.is_empty() {
                    let start = layer.start;
                    let end = event.range.end;
                    let child = layer.read(text, end)?;
                    let (parent, slot) = parents
                        .pop()
                        .ok_or_else(|| Error::custom("missing stored query parent"))?;
                    layer = parent;
                    layer.local.push_str(&text[layer.cursor..start]);
                    // Reserve precisely the typed child slot consumed by the owning
                    // Serde implementation. Only complete children leave this reader.
                    if vacant.is_empty() {
                        vacant = serde_json::to_string(&empty_query())?;
                    }
                    layer.local.push_str(&vacant);
                    layer.cursor = end;
                    layer.children.push((slot, child));
                }
            }
            token => {
                let role = path.last_mut().map_or(Role::Query, Container::value);
                if matches!(token, JSONToken::StartObject | JSONToken::StartArray) {
                    if role == Role::Query && !path.is_empty() {
                        let slot = Destination::select(&path)?;
                        parents.push((layer, slot));
                        layer = Layer {
                            start: event.range.start,
                            cursor: event.range.start,
                            ..Layer::default()
                        };
                    }
                    path.push(Container {
                        role,
                        field: Role::Ignored,
                        next: 0,
                        side: None,
                    });
                }
            }
        }
    }
    layer.read(text, text.len())
}
