//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Identities and analyzed target entries shared by stored SELECT expressions.

use super::{invalid, Field, Node};
use crate::ast::Quantifier;
use crate::SQLError;

pub(super) fn range_index(value: i64) -> Result<usize, SQLError> {
    usize::try_from(value)
        .ok()
        .and_then(|number| number.checked_sub(1))
        .ok_or_else(|| invalid("invalid stored range table index"))
}

/// Stored trees use the `PostgreSQL` discriminant preceding its generated protobuf value.
pub(super) fn native_discriminant(value: impl Into<i32>) -> Field {
    (i64::from(value.into()) - 1).into()
}

impl Node {
    /// The parser's generated enum reserves zero for its undefined variant. Stored trees use the native discriminant.
    pub(super) fn native_enum<T: TryFrom<i32>>(&self, field: &str) -> Result<T, SQLError> {
        let value = self.integer(field)?;
        i32::try_from(value)
            .ok()
            .filter(|number| *number >= 0)
            .and_then(|number| number.checked_add(1))
            .and_then(|number| T::try_from(number).ok())
            .ok_or_else(|| invalid(format!("invalid {field} value {value} in {}", self.kind)))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SubLinkType {
    Exists,
    Scalar,
    Array,
    RowComparison,
    Quantified(Quantifier),
}

impl SubLinkType {
    pub(super) fn native(self) -> pg_query::protobuf::SubLinkType {
        use pg_query::protobuf::SubLinkType as NativeSubLink;
        match self {
            Self::Exists => NativeSubLink::ExistsSublink,
            Self::Scalar => NativeSubLink::ExprSublink,
            Self::Array => NativeSubLink::ArraySublink,
            Self::RowComparison => NativeSubLink::RowcompareSublink,
            Self::Quantified(Quantifier::Any) => NativeSubLink::AnySublink,
            Self::Quantified(Quantifier::All) => NativeSubLink::AllSublink,
        }
    }

    pub(super) fn read(link: &Node) -> Result<(Self, &Node), SQLError> {
        use pg_query::protobuf::SubLinkType as NativeSubLink;
        let kind = match link.native_enum::<NativeSubLink>("subLinkType")? {
            NativeSubLink::ExistsSublink => Self::Exists,
            NativeSubLink::ExprSublink => Self::Scalar,
            NativeSubLink::ArraySublink => Self::Array,
            NativeSubLink::RowcompareSublink => Self::RowComparison,
            NativeSubLink::AnySublink => Self::Quantified(Quantifier::Any),
            NativeSubLink::AllSublink => Self::Quantified(Quantifier::All),
            value => {
                return Err(SQLError::Unsupported(format!(
                    "catalog sublink type {value:?}"
                )))
            }
        };
        let Field::Node(query) = link.field("subselect")? else {
            return Err(invalid("expected a query in a stored sublink"));
        };
        if query.kind != "QUERY"
            || query.native_enum::<pg_query::protobuf::CmdType>("commandType")?
                != pg_query::protobuf::CmdType::CmdSelect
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
