//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Identities and analyzed target entries shared by stored SELECT expressions.

use super::{invalid, Field, Node};
use crate::SQLError;

/// Native `SubLinkType` values from `PostgreSQL`'s primnodes.h.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub(super) enum SubLinkType {
    Exists = 0,
    Scalar = 4,
}

impl SubLinkType {
    pub(super) fn read(link: &Node) -> Result<(Self, &Node), SQLError> {
        let kind = match link.integer("subLinkType")? {
            value if value == Self::Exists as i64 => Self::Exists,
            value if value == Self::Scalar as i64 => Self::Scalar,
            value => {
                return Err(SQLError::Unsupported(format!(
                    "catalog sublink type {value}"
                )))
            }
        };
        let Field::Node(query) = link.field("subselect")? else {
            return Err(invalid("expected a query in a stored sublink"));
        };
        if query.kind != "QUERY"
            || query.integer("commandType")? != 1
            || query.boolean("isReturn")?
        {
            return Err(invalid("expected a SELECT query in a stored expression"));
        }
        Ok((kind, query))
    }
}

pub(super) fn target_entries(
    query: &Node,
) -> Result<impl Iterator<Item = Result<&Node, SQLError>>, SQLError> {
    Ok(super::list(query, "targetList")?
        .iter()
        .filter_map(|field| match field {
            Field::Node(target) if target.kind == "TARGETENTRY" => {
                match target.boolean("resjunk") {
                    Ok(true) => None,
                    Ok(false) => Some(Ok(target)),
                    Err(error) => Some(Err(error)),
                }
            }
            _ => Some(Err(invalid("expected a SELECT target entry"))),
        }))
}
