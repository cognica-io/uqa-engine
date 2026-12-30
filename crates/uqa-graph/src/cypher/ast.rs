//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cypher AST. Mirrors the openCypher subset implemented by the
//! UQA Cypher subset: `MATCH`, `OPTIONAL MATCH`, `CREATE`, `MERGE`,
//! `SET`, `DELETE`, `DETACH DELETE`, `RETURN`, `WITH`, `WHERE`,
//! `ORDER BY`, `SKIP`, `LIMIT`, `UNWIND`.

use std::collections::BTreeMap;

use uqa_core::Value;

// -- Expressions ----------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct PropertyAccess {
    pub variable: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Parameter {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Literal {
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    pub name: String,
}

/// The parser selects a Cypher operation once. Function spelling is retained
/// for the result label and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CypherFunction {
    Cast(uqa_core::agtype::Typecast),
    Exists,
    ID,
    StartID,
    EndID,
    Label,
    Labels,
    Type,
    Keys,
    Properties,
    StartNode,
    EndNode,
    Length,
    Size,
    Coalesce,
    Head,
    Last,
    Tail,
    Reverse,
    ToUpper,
    ToLower,
    Trim,
    LTrim,
    RTrim,
    Left,
    Right,
    Substring,
    Split,
    Replace,
    ToString,
    ToInteger,
    ToFloat,
    ToBoolean,
    Abs,
    Sign,
    Ceil,
    Floor,
    Round,
    Sqrt,
    Log,
    Log10,
    Exp,
    E,
    Pi,
    Range,
    Timestamp,
    Nodes,
    Relationships,
    Count,
    Sum,
    Avg,
    Min,
    Max,
    Collect,
    Unknown,
}

impl CypherFunction {
    pub(super) fn parse(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "exists" => Self::Exists,
            "id" => Self::ID,
            "start_id" => Self::StartID,
            "end_id" => Self::EndID,
            "label" => Self::Label,
            "labels" => Self::Labels,
            "type" => Self::Type,
            "keys" => Self::Keys,
            "properties" => Self::Properties,
            "startnode" => Self::StartNode,
            "endnode" => Self::EndNode,
            "length" => Self::Length,
            "size" => Self::Size,
            "coalesce" => Self::Coalesce,
            "head" => Self::Head,
            "last" => Self::Last,
            "tail" => Self::Tail,
            "reverse" => Self::Reverse,
            "toupper" => Self::ToUpper,
            "tolower" => Self::ToLower,
            "trim" => Self::Trim,
            "ltrim" => Self::LTrim,
            "rtrim" => Self::RTrim,
            "left" => Self::Left,
            "right" => Self::Right,
            "substring" => Self::Substring,
            "split" => Self::Split,
            "replace" => Self::Replace,
            "tostring" => Self::ToString,
            "tointeger" => Self::ToInteger,
            "tofloat" => Self::ToFloat,
            "toboolean" => Self::ToBoolean,
            "abs" => Self::Abs,
            "sign" => Self::Sign,
            "ceil" => Self::Ceil,
            "floor" => Self::Floor,
            "round" => Self::Round,
            "sqrt" => Self::Sqrt,
            "log" => Self::Log,
            "log10" => Self::Log10,
            "exp" => Self::Exp,
            "e" => Self::E,
            "pi" => Self::Pi,
            "range" => Self::Range,
            "timestamp" => Self::Timestamp,
            "nodes" => Self::Nodes,
            "relationships" => Self::Relationships,
            "count" => Self::Count,
            "sum" => Self::Sum,
            "avg" => Self::Avg,
            "min" => Self::Min,
            "max" => Self::Max,
            "collect" => Self::Collect,

            _ => Self::Unknown,
        }
    }

    pub(super) const fn is_aggregate(self) -> bool {
        matches!(
            self,
            Self::Count | Self::Sum | Self::Avg | Self::Min | Self::Max | Self::Collect
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FunctionCall {
    pub operation: CypherFunction,
    pub name: String,
    pub args: Vec<CypherExpr>,
    pub distinct: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOperator {
    Not,
    Negate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOperator {
    And,
    Or,
    Xor,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Add,
    Subtract,
    Multiply,
    Divide,
    Power,
    Remainder,
    Regex,
    StartsWith,
    EndsWith,
    Contains,
}

impl BinaryOperator {
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::And => "AND",
            Self::Or => "OR",
            Self::Xor => "XOR",
            Self::Equal => "=",
            Self::NotEqual => "<>",
            Self::Less => "<",
            Self::LessEqual => "<=",
            Self::Greater => ">",
            Self::GreaterEqual => ">=",
            Self::Add => "+",
            Self::Subtract => "-",
            Self::Multiply => "*",
            Self::Divide => "/",
            Self::Power => "^",
            Self::Remainder => "%",
            Self::Regex => "=~",
            Self::StartsWith => "STARTS WITH",
            Self::EndsWith => "ENDS WITH",
            Self::Contains => "CONTAINS",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BinaryOp {
    pub op: BinaryOperator,
    pub left: Box<CypherExpr>,
    pub right: Box<CypherExpr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UnaryOp {
    pub op: UnaryOperator,
    pub operand: Box<CypherExpr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListIndex {
    pub expr: Box<CypherExpr>,
    pub index: Box<CypherExpr>,
}

/// `expr[start..end]` slice; either bound may be omitted. Slices are
/// end-exclusive and support negative offsets.
#[derive(Debug, Clone, PartialEq)]
pub struct ListSlice {
    pub expr: Box<CypherExpr>,
    pub start: Option<Box<CypherExpr>>,
    pub end: Option<Box<CypherExpr>>,
}

/// `[variable IN list WHERE filter | map]` list comprehension.
#[derive(Debug, Clone, PartialEq)]
pub struct ListComprehension {
    pub variable: String,
    pub list_expr: Box<CypherExpr>,
    pub filter: Option<Box<CypherExpr>>,
    pub map_expr: Option<Box<CypherExpr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InList {
    pub expr: Box<CypherExpr>,
    pub list_expr: Box<CypherExpr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IsNull {
    pub expr: Box<CypherExpr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IsNotNull {
    pub expr: Box<CypherExpr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaseExpr {
    pub operand: Option<Box<CypherExpr>>,
    pub whens: Vec<(CypherExpr, CypherExpr)>,
    pub else_expr: Option<Box<CypherExpr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListLiteral {
    pub elements: Vec<CypherExpr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MapLiteral {
    pub pairs: Vec<(String, CypherExpr)>,
}

/// Top-level expression node.
#[derive(Debug, Clone, PartialEq)]
pub enum CypherExpr {
    PropertyAccess(PropertyAccess),
    Parameter(Parameter),
    Literal(Literal),
    Variable(Variable),
    FunctionCall(FunctionCall),
    BinaryOp(BinaryOp),
    UnaryOp(UnaryOp),
    ListIndex(ListIndex),
    ListSlice(ListSlice),
    ListComprehension(ListComprehension),
    InList(InList),
    IsNull(IsNull),
    IsNotNull(IsNotNull),
    CaseExpr(CaseExpr),
    ListLiteral(ListLiteral),
    MapLiteral(MapLiteral),
    /// `exists((a)-[:R]->(b))` pattern predicate.
    ExistsPattern(PathPattern),
}

impl CypherExpr {
    /// Visit expression children in source order. A pattern predicate owns a
    /// separate pattern scope, which the caller visits as a path.
    pub(super) fn try_for_each_child<E>(
        &self,
        mut visit: impl FnMut(&Self) -> Result<(), E>,
    ) -> Result<(), E> {
        match self {
            Self::FunctionCall(call) => call.args.iter().try_for_each(visit)?,
            Self::BinaryOp(op) => {
                visit(&op.left)?;
                visit(&op.right)?;
            }
            Self::UnaryOp(op) => visit(&op.operand)?,
            Self::ListIndex(index) => {
                visit(&index.expr)?;
                visit(&index.index)?;
            }
            Self::ListSlice(slice) => {
                visit(&slice.expr)?;
                for bound in slice.start.iter().chain(&slice.end) {
                    visit(bound)?;
                }
            }
            Self::ListComprehension(list) => {
                visit(&list.list_expr)?;
                for child in list.filter.iter().chain(&list.map_expr) {
                    visit(child)?;
                }
            }
            Self::InList(list) => {
                visit(&list.expr)?;
                visit(&list.list_expr)?;
            }
            Self::IsNull(arg) => visit(&arg.expr)?,
            Self::IsNotNull(arg) => visit(&arg.expr)?,
            Self::CaseExpr(case) => {
                if let Some(operand) = &case.operand {
                    visit(operand)?;
                }
                for (condition, value) in &case.whens {
                    visit(condition)?;
                    visit(value)?;
                }
                if let Some(other) = &case.else_expr {
                    visit(other)?;
                }
            }
            Self::ListLiteral(list) => list.elements.iter().try_for_each(visit)?,
            Self::MapLiteral(map) => {
                for (_, value) in &map.pairs {
                    visit(value)?;
                }
            }
            Self::ExistsPattern(_)
            | Self::PropertyAccess(_)
            | Self::Parameter(_)
            | Self::Literal(_)
            | Self::Variable(_) => {}
        }
        Ok(())
    }
}

// -- Patterns ------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct NodePattern {
    pub variable: Option<String>,
    pub labels: Vec<String>,
    pub properties: Option<BTreeMap<String, CypherExpr>>,
}

/// Direction of a relationship pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelDirection {
    /// `-[...]->`
    Right,
    /// `<-[...]-`
    Left,
    /// `-[...]-`
    Both,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RelPattern {
    pub variable: Option<String>,
    pub types: Vec<String>,
    pub properties: Option<BTreeMap<String, CypherExpr>>,
    pub direction: RelDirection,
    /// `None` = exactly 1; `Some` = variable-length lower bound
    /// (`*<min>..<max>`).
    pub min_hops: Option<u32>,
    /// `None` = unbounded (or exactly 1 if `min_hops` is also `None`).
    pub max_hops: Option<u32>,
}

impl RelPattern {
    pub(super) fn is_variable_length(&self) -> bool {
        self.min_hops.is_some() || self.max_hops.is_some()
    }
}

/// One element in a path: a node or a relationship.
#[derive(Debug, Clone, PartialEq)]
pub enum PathElement {
    Node(NodePattern),
    Rel(RelPattern),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathPattern {
    /// Path variable when the pattern is `p = (...)-[...]-(...)`.
    pub variable: Option<String>,
    pub elements: Vec<PathElement>,
}

// -- Clauses --------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct MatchClause {
    pub patterns: Vec<PathPattern>,
    pub r#where: Option<CypherExpr>,
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateClause {
    pub patterns: Vec<PathPattern>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MergeClause {
    pub pattern: PathPattern,
    pub on_create_set: Option<Vec<SetItem>>,
    pub on_match_set: Option<Vec<SetItem>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOperator {
    /// `=`
    Assign,
    /// `+=`
    Update,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SetItem {
    pub target: CypherExpr,
    pub value: CypherExpr,
    pub operator: SetOperator,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SetClause {
    pub items: Vec<SetItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeleteClause {
    pub expressions: Vec<CypherExpr>,
    pub detach: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReturnItem {
    pub expr: CypherExpr,
    pub alias: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderByItem {
    pub expr: CypherExpr,
    pub ascending: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReturnClause {
    pub items: Vec<ReturnItem>,
    pub distinct: bool,
    pub order_by: Option<Vec<OrderByItem>>,
    pub skip: Option<CypherExpr>,
    pub limit: Option<CypherExpr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WithClause {
    pub items: Vec<ReturnItem>,
    pub distinct: bool,
    pub order_by: Option<Vec<OrderByItem>>,
    pub skip: Option<CypherExpr>,
    pub limit: Option<CypherExpr>,
    pub r#where: Option<CypherExpr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UnwindClause {
    pub expr: CypherExpr,
    pub variable: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CypherClause {
    Match(MatchClause),
    Create(CreateClause),
    Merge(MergeClause),
    Set(SetClause),
    Delete(DeleteClause),
    Return(ReturnClause),
    With(WithClause),
    Unwind(UnwindClause),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CypherQuery {
    pub clauses: Vec<CypherClause>,
}

impl CypherQuery {
    /// Whether execution can change graph data.
    #[must_use]
    pub fn mutates_graph(&self) -> bool {
        self.clauses.iter().any(|clause| {
            matches!(
                clause,
                CypherClause::Create(_)
                    | CypherClause::Merge(_)
                    | CypherClause::Set(_)
                    | CypherClause::Delete(_)
            )
        })
    }
}
