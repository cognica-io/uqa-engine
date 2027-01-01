//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use serde::{Deserialize, Serialize};

use super::{Expr, FunctionBinding, InternalRelationId, SelectStmt};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FromClause {
    /// Execution-scoped rows with an opaque identity and no SQL-visible names.
    #[serde(skip)]
    #[doc(hidden)]
    RetainedRows(super::RetainedRowSource),
    /// `FROM <table> [AS <alias>]`.
    Table {
        /// Durable catalog identity, including an explicit schema when present.
        name: String,
        /// Relation name visible to SQL column binding before an alias is applied.
        qualifier: crate::ast::TableQualifier,
        alias: Option<String>,
        /// Positional names exposed by the range-table alias.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        column_aliases: Vec<String>,
        /// Creation-bound physical columns of a stored table source, before positional aliases. Column deletion and renaming update this list; later additions do not change its shape.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bound_columns: Option<Vec<String>>,
        /// Ordinary references include inheritance children; `ONLY table`
        /// clears this flag.
        #[serde(default = "default_include_descendants")]
        include_descendants: bool,
    },
    /// `FROM left <kind> right ON predicate`. `lateral` permits the explicit right input to reference preceding sources; actual references determine whether execution needs each left row.
    Join {
        /// Preserve separate FROM/USING list entries when their Cartesian product is represented by a join.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        comma: bool,
        left: Box<FromClause>,
        right: Box<FromClause>,
        kind: JoinKind,
        /// Boolean qualification supplied by `ON`. This is mutually
        /// exclusive with `using` and `natural` in parser-produced trees.
        on: Option<Expr>,
        /// `PostgreSQL` `USING (column, ...) [AS alias]` metadata. The column
        /// list must remain explicit until both input row types are known so
        /// binding can validate each side and construct the merged output.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        using: Option<JoinUsing>,
        /// `NATURAL` derives its `USING` list from the visible columns of both
        /// input row types at binding time.
        #[serde(default)]
        natural: bool,
        /// Alias applied to the complete parenthesized JOIN result. When
        /// present, the input relation names are hidden from the enclosing
        /// query level.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<String>,
        /// Positional aliases for the JOIN output after USING/NATURAL shaping.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        column_aliases: Vec<String>,
        #[allow(dead_code)]
        lateral: bool,
    },
    /// `FROM (VALUES (...)...) [AS <alias>(<col_aliases>)]`.
    Values {
        /// Whether this range item may read preceding FROM items at its query level.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lateral: bool,
        rows: Vec<Vec<Expr>>,
        alias: Option<String>,
        column_aliases: Vec<String>,
        /// Opaque identity for an engine-injected, SQL-invisible VALUES row
        /// carrier. Parser-produced VALUES sources always leave this unset.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[doc(hidden)]
        internal_relation: Option<InternalRelationId>,
        /// Declared physical attribute types for an internal VALUES carrier;
        /// needed even when the carrier has zero rows.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[doc(hidden)]
        internal_column_types: Vec<Option<super::ColumnType>>,
        /// Implicit collation identities of internal attributes, independent of row presence. An absent legacy vector uses each declared type's default.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[doc(hidden)]
        internal_column_collations: Vec<Option<u32>>,
    },
    /// `FROM <fn>(<args>) [AS <alias>(<col_aliases>)]` -- e.g.
    /// `generate_series(1, 5)`, `unnest(arr)`, `regexp_split_to_table`,
    /// `json_each(...)`, `cypher(...) AS (col agtype, ...)`.
    Function {
        name: crate::ast::CallName,
        /// Exact catalog routine identity for a stored expression tree. Parser-produced trees leave this unset and catalog owners bind it before persistence.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding: Option<FunctionBinding>,
        /// Local function identifier used as `PostgreSQL`'s default output column label. Kept separate from the catalog-qualified lookup name so quoted identifiers containing `.` remain indivisible.
        output_name: String,
        /// Catalog relations bound to a tuple-producing operator join, kept separate from scalar arguments so each operand retains its own name-resolution, dependency, planning, and execution context.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relations: Option<OperatorJoinRelations>,
        args: Vec<Expr>,
        alias: Option<String>,
        column_aliases: Vec<String>,
        /// Append `PostgreSQL`'s one-based `bigint` ordinality column after the function's ordinary output columns.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ordinality: bool,
        /// Types in a column definition list, empty for an alias that only renames columns. Declarations preserve qualification, identifier case and modifiers until catalog binding.
        #[serde(default)]
        column_types: Vec<String>,
    },
    /// One `PostgreSQL` range-function group. This represents explicit
    /// `ROWS FROM (...)` syntax and the parser transform of an unqualified
    /// multi-argument `unnest(a, b, ...)` into independent unary
    /// `pg_catalog.unnest` members. Members are evaluated independently and
    /// their result columns are concatenated in declaration order.
    FunctionGroup {
        functions: Vec<TableFunction>,
        /// Alias applied to the complete group rather than to an individual
        /// member.
        alias: Option<String>,
        /// Positional aliases for the concatenated group output.
        column_aliases: Vec<String>,
        /// Append one group-wide, one-based `bigint` ordinality column after
        /// every member's ordinary output columns.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ordinality: bool,
    },
    /// `FROM (SELECT ...) AS <alias>` -- subquery as a relation.
    /// The body re-runs as if a CTE; the alias renames the result
    /// columns when supplied.
    Subquery {
        /// Whether this range item may read preceding FROM items at its query level.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lateral: bool,
        body: Box<SelectStmt>,
        alias: Option<String>,
        column_aliases: Vec<String>,
    },
}

const fn default_include_descendants() -> bool {
    true
}

/// One function inside a [`FromClause::FunctionGroup`].
///
/// A member owns its column definition list because `ROWS FROM` permits a
/// distinct `AS (name type, ...)` clause after each call. The range item's
/// relation alias, positional aliases, and ordinality remain on the enclosing
/// group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableFunction {
    pub name: crate::ast::CallName,
    /// Exact catalog routine identity for a stored expression tree. Parser-produced trees leave this unset and catalog owners bind it before persistence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<FunctionBinding>,
    pub output_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relations: Option<OperatorJoinRelations>,
    pub args: Vec<Expr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub column_aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub column_types: Vec<String>,
}

/// The two independently bound catalog relations consumed by an operator-join table function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorJoinRelations {
    pub left: String,
    pub right: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinUsing {
    pub columns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

impl FromClause {
    /// Explicit LATERAL permission belongs to the range item, including a left operand inside a nested join.
    pub fn is_explicitly_lateral(&self) -> bool {
        matches!(
            self,
            Self::Values { lateral: true, .. } | Self::Subquery { lateral: true, .. }
        )
    }

    /// All table names referenced under this clause, in declaration
    /// order. Used by the compiler to resolve unqualified column refs.
    pub fn collect_tables(&self, out: &mut Vec<(String, Option<String>)>) {
        match self {
            FromClause::RetainedRows(_) => {}
            FromClause::Table {
                name,
                qualifier,
                alias,
                ..
            } => out.push((
                name.clone(),
                Some(alias.as_ref().unwrap_or(qualifier).clone()),
            )),
            FromClause::Join { left, right, .. } => {
                left.collect_tables(out);
                right.collect_tables(out);
            }
            FromClause::Values { alias, .. }
            | FromClause::Function { alias, .. }
            | FromClause::FunctionGroup { alias, .. }
            | FromClause::Subquery { alias, .. } => {
                if let Some(a) = alias {
                    out.push((a.clone(), Some(a.clone())));
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
    Cross,
}

impl JoinKind {
    pub(crate) fn from_node(node: pg_query::protobuf::JoinType, qualified: bool) -> Option<Self> {
        use pg_query::protobuf::JoinType;
        match node {
            JoinType::JoinInner => Some(if qualified { Self::Inner } else { Self::Cross }),
            JoinType::JoinLeft => Some(Self::Left),
            JoinType::JoinRight => Some(Self::Right),
            JoinType::JoinFull => Some(Self::Full),
            _ => None,
        }
    }

    pub(crate) fn node_type(self) -> pg_query::protobuf::JoinType {
        use pg_query::protobuf::JoinType;
        match self {
            Self::Inner | Self::Cross => JoinType::JoinInner,
            Self::Left => JoinType::JoinLeft,
            Self::Right => JoinType::JoinRight,
            Self::Full => JoinType::JoinFull,
        }
    }

    pub(crate) fn range_name(alias: Option<&str>) -> &str {
        alias.unwrap_or("unnamed_join")
    }

    /// Express this join in probe/build order without changing the SQL output layout.
    pub const fn probe_kind(self, build_left: bool) -> Self {
        match (self, build_left) {
            (Self::Left, true) => Self::Right,
            (Self::Right, true) => Self::Left,
            _ => self,
        }
    }

    /// Which inputs can acquire nulls from this join or an enclosing join.
    pub fn input_nullability(self, inherited: bool) -> (bool, bool) {
        match self {
            Self::Left => (inherited, true),
            Self::Right => (true, inherited),
            Self::Full => (true, true),
            Self::Inner | Self::Cross => (inherited, inherited),
        }
    }

    pub fn sql_keyword(self, qualified: bool) -> &'static str {
        match self {
            Self::Inner if qualified => "JOIN",
            Self::Inner | Self::Cross => "CROSS JOIN",
            Self::Left => "LEFT JOIN",
            Self::Right => "RIGHT JOIN",
            Self::Full => "FULL JOIN",
        }
    }
}
