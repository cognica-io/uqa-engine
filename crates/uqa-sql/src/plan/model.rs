//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Serializable relational, command, source, and scalar plan data model.

use super::{NullsOrder, ScalarExpr, SetOpKind};
use crate::catalog::roles::RoleReference;

const fn default_include_descendants() -> bool {
    true
}

/// One fully lowered SQL statement.
///
/// There is deliberately no `Legacy`, `Opaque`, or raw-`Statement` variant:
/// adding a SQL statement kind must update the exhaustive lowerer and the
/// physical driver.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum UnifiedPlan {
    Query(Box<QueryPlan>),
    Command(Box<CommandPlan>),
}

/// A statement root borrowed from either a complete plan or a utility's relational child. Borrowing does not copy the child or assert that its analysis or optimization has run.
#[derive(Debug, Clone, Copy)]
pub enum PlanRef<'a> {
    Query(&'a QueryPlan),
    Command(&'a CommandPlan),
}

impl PlanRef<'_> {
    /// Create an ordinary mutable destination with one copy of the borrowed tree. Resource-controlled immutable copies use `clone_executable_with_control`.
    pub fn to_owned(self) -> UnifiedPlan {
        match self {
            Self::Query(query) => UnifiedPlan::Query(Box::new(query.clone())),
            Self::Command(command) => UnifiedPlan::Command(Box::new(command.clone())),
        }
    }
}

impl<'a> From<&'a UnifiedPlan> for PlanRef<'a> {
    fn from(plan: &'a UnifiedPlan) -> Self {
        match plan {
            UnifiedPlan::Query(query) => Self::Query(query),
            UnifiedPlan::Command(command) => Self::Command(command),
        }
    }
}

/// A relational query with its CTE scope and one relational root.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct QueryPlan {
    /// Positional output metadata from this statement's analysis. Stored syntax must be analyzed in its next catalog scope instead of retaining these descriptors.
    #[serde(skip)]
    pub analyzed_output: Option<crate::RowSchema>,
    /// Already-analyzed input layouts, consumed before any optimizer rewrite changes source topology. Stored syntax never retains them.
    #[serde(skip)]
    pub analyzed_source: Option<super::SharedAnalyzedSource>,
    /// Grouping-set equality established before scalar optimization. Stored SQL retains its original grouping syntax.
    #[serde(skip)]
    pub analyzed_grouping: Option<crate::semantics::grouping_sets::AnalyzedGroupingSets>,
    /// Whether relation references in this tree are stored catalog identities rather than names that must be resolved in the executing session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relations_bound: bool,
    /// Relation authorization retained when a rewritten query is nested beneath another statement's owner. SQL-visible identity and function privileges remain the invoking session's.
    #[serde(skip)]
    pub relation_privilege_subject: Option<crate::catalog::roles::RoleReference>,
    pub ctes: Vec<CTEPlan>,
    pub root: RelationalPlan,
}

/// Input schemas from one ordered analysis, sharing immutable row metadata. Join children preserve their own namespaces before the join's aliases and USING projection.
#[derive(Debug, Clone)]
pub struct AnalyzedSource {
    pub schema: crate::RowSchema,
    pub children: Option<Box<(Self, Self)>>,
}

/// A named query child owned by a [`QueryPlan`].
#[derive(Debug, Clone)]
pub struct CTEPlan {
    pub name: String,
    pub columns: Vec<String>,
    pub recursive: bool,
    pub materialization: crate::ast::CTEMaterialization,
    pub search: Option<CTESearchPlan>,
    pub cycle: Option<CTECyclePlan>,
    pub body: CTEPlanBody,
}

/// A relational CTE or a command whose RETURNING relation feeds its consumers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename = "CtePlanBody")]
pub enum CTEPlanBody {
    #[serde(rename = "query")]
    Query(Box<QueryPlan>),
    #[serde(rename = "command")]
    Command(Box<CommandPlan>),
}

impl<'a> From<&'a CTEPlanBody> for PlanRef<'a> {
    fn from(body: &'a CTEPlanBody) -> Self {
        match body {
            CTEPlanBody::Query(query) => Self::Query(query),
            CTEPlanBody::Command(command) => Self::Command(command),
        }
    }
}

impl CTEPlanBody {
    pub fn query(&self) -> Option<&QueryPlan> {
        match self {
            Self::Query(query) => Some(query),
            Self::Command(_) => None,
        }
    }

    pub fn query_mut(&mut self) -> Option<&mut QueryPlan> {
        match self {
            Self::Query(query) => Some(query),
            Self::Command(_) => None,
        }
    }

    pub const fn modifies_data(&self) -> bool {
        matches!(self, Self::Command(_))
    }

    /// Whether this WITH definition exposes a relation to its consumers.
    pub fn returns_rows(&self) -> bool {
        match self {
            Self::Query(_) => true,
            Self::Command(command) => command
                .returning()
                .is_some_and(|returning| !returning.is_empty()),
        }
    }

    pub fn into_plan(self) -> UnifiedPlan {
        match self {
            Self::Query(query) => UnifiedPlan::Query(query),
            Self::Command(command) => UnifiedPlan::Command(command),
        }
    }
}

impl From<UnifiedPlan> for CTEPlanBody {
    fn from(plan: UnifiedPlan) -> Self {
        match plan {
            UnifiedPlan::Query(query) => Self::Query(query),
            UnifiedPlan::Command(command) => Self::Command(command),
        }
    }
}

/// Generated traversal-order column for a recursive CTE.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename = "CteSearchPlan")]
pub struct CTESearchPlan {
    pub columns: Vec<String>,
    pub breadth_first: bool,
    pub sequence_column: String,
}

/// Generated cycle mark and path columns for a recursive CTE.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename = "CteCyclePlan")]
pub struct CTECyclePlan {
    pub columns: Vec<String>,
    pub mark_column: String,
    pub mark_value: ScalarExpr,
    pub mark_default: ScalarExpr,
    pub path_column: String,
}

/// Relational nodes common to ordinary SQL, retrieval SQL, and table/graph
/// functions.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum RelationalPlan {
    /// A single SELECT query block. Its source is a separate plan tree and its
    /// compute phase is classified as projection, aggregation, or windowing.
    QueryBlock(Box<QueryBlockPlan>),
    /// SQL set operations own both input plans; combined ordering and slicing
    /// are properties of the set node rather than either branch.
    SetOp {
        kind: SetOpKind,
        all: bool,
        left: Box<QueryPlan>,
        right: Box<QueryPlan>,
        order_by: Vec<OrderPlan>,
        limit: Option<Box<ScalarExpr>>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        with_ties: bool,
        offset: Option<Box<ScalarExpr>>,
        subqueries: Vec<QueryPlan>,
    },
    /// Standalone `VALUES`, used both as a statement and as a relational
    /// source. Each cell remains an expression so parameters/functions bind at
    /// execution time.
    Values {
        rows: Vec<Vec<ScalarExpr>>,
        subqueries: Vec<QueryPlan>,
    },
}

/// One SELECT block after `WITH` and set-operation structure has been pulled
/// into explicit parent/child nodes.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct QueryBlockPlan {
    /// Transient outer-column substitutions whose local namespace is supplied by a runtime row descriptor. Stored syntax never retains an execution's view rewrite.
    #[serde(skip)]
    pub deferred_outer_rewrites: Vec<crate::semantics::view_rewrite::DeferredOuterRewrite>,
    /// The canonical owners of window inputs; calls keep resolved execution copies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<crate::ast::WindowDefinition<crate::ir::ScalarWindowSpec>>,
    pub projections: Vec<ProjectionPlan>,
    /// Analyzed column reads retained when unused outputs are removed. These names authorize access but never evaluate the discarded values.
    #[serde(default, skip_serializing_if = "uqa_core::memory::OwnedSet::is_empty")]
    pub privilege_columns: uqa_core::memory::OwnedSet<crate::ColumnIdentity>,
    /// Local scalar-query slots whose relation and column privileges are still required after an output is pruned.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub privilege_subqueries: Vec<usize>,
    pub from: Option<SourcePlan>,
    pub r#where: Option<ScalarExpr>,
    pub compute: ComputePlan,
    pub group_by: Vec<ScalarExpr>,
    pub grouping_sets: Vec<Vec<ScalarExpr>>,
    /// Target-list positions selected by each grouping-set key before
    /// optimization. Equal scalar values can belong to different targets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grouping_targets: Vec<Vec<Option<usize>>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub group_distinct: bool,
    pub having: Option<ScalarExpr>,
    pub order_by: Vec<OrderPlan>,
    pub limit: Option<ScalarExpr>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub with_ties: bool,
    pub offset: Option<ScalarExpr>,
    pub distinct: bool,
    pub distinct_on: Vec<ScalarExpr>,
    pub subqueries: Vec<QueryPlan>,
    pub access: AccessPathPlan,
    /// `FOR UPDATE` / `FOR SHARE` clauses belonging to this query block.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locking: Vec<crate::ast::LockingClause>,
}

// Nested query blocks also appear in the text EXPLAIN representation.
impl std::fmt::Debug for QueryBlockPlan {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut block = formatter.debug_struct("QueryBlockPlan");
        block
            .field("deferred_outer_rewrites", &self.deferred_outer_rewrites)
            .field("windows", &self.windows)
            .field("projections", &self.projections)
            .field("privilege_columns", &self.privilege_columns);
        if !self.privilege_subqueries.is_empty() {
            block.field("privilege_subqueries", &self.privilege_subqueries);
        }
        if !self.grouping_targets.is_empty() {
            block.field("grouping_targets", &self.grouping_targets);
        }
        block
            .field("from", &self.from)
            .field("where", &self.r#where)
            .field("compute", &self.compute)
            .field("group_by", &self.group_by)
            .field("grouping_sets", &self.grouping_sets)
            .field("group_distinct", &self.group_distinct)
            .field("having", &self.having)
            .field("order_by", &self.order_by)
            .field("limit", &self.limit)
            .field("with_ties", &self.with_ties)
            .field("offset", &self.offset)
            .field("distinct", &self.distinct)
            .field("distinct_on", &self.distinct_on)
            .field("subqueries", &self.subqueries)
            .field("access", &self.access)
            .field("locking", &self.locking)
            .finish()
    }
}

/// Cross-paradigm access decision made after the relational and scalar
/// portions of a query block have both been lowered.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum AccessPathPlan {
    /// Ordinary row-source execution.
    Row,
    /// Use the shared document-support/operator algebra for the block predicate.
    OperatorTree {
        /// The relational ORDER BY/OFFSET/LIMIT can be pushed into the
        /// retrieval function before row materialization.
        score_limit_pushdown: bool,
    },
    /// Split a mixed predicate into posting-list candidates followed by
    /// row-level residual evaluation.
    Hybrid,
    /// Stream the heap in tuple order, with no materialized key set.
    Sequential,
    /// Materialize index matches before visiting the corresponding heap tuples.
    Bitmap,
}

impl AccessPathPlan {
    pub const fn uses_operator_tree(&self) -> bool {
        matches!(self, Self::OperatorTree { .. } | Self::Bitmap)
    }
}

/// Physical strategy selected for a relational join.
///
/// `Auto` is used for an unreordered SQL join and lets physical lowering pick
/// hash execution for a splittable equality predicate or nested-loop execution
/// otherwise. `DPccp` compares hashing with scanning the unique inner key or
/// probing its index for each outer value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum JoinExecutionStrategy {
    #[default]
    Auto,
    /// Build a hash table from the right input.
    Hash,
    IndexNestedLoop {
        /// Zero-based declaration position in the inner table, which has at most 1,600 attributes.
        inner_column: u16,
    },
    /// Preserve the SQL column order while building the smaller left input.
    HashBuildLeft,
    /// Test the equality against the ordinary inner scan. A unique key
    /// allows the executor to advance to the next outer row at the first match.
    NestedLoop { unique_column: Option<u16> },
    /// Merge a singleton left input with the ordered unique key of the
    /// right table. The physical outer scan is on the right.
    Merge { ordered_column: u16 },
}

impl JoinExecutionStrategy {
    /// Which SQL input is the inner child in the physical plan.
    pub const fn inner_is_left(self) -> bool {
        matches!(self, Self::HashBuildLeft | Self::Merge { .. })
    }

    /// The build input is the inner child of the physical hash join.
    pub const fn hash_build_left(self) -> Option<bool> {
        match self {
            Self::Hash => Some(false),
            Self::HashBuildLeft => Some(true),
            Self::Auto
            | Self::IndexNestedLoop { .. }
            | Self::NestedLoop { .. }
            | Self::Merge { .. } => None,
        }
    }
}

/// One independently resolved and bound function inside a range-function group.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TableFunctionPlan {
    pub name: crate::ast::CallName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<crate::ast::FunctionBinding>,
    #[serde(default)]
    pub output_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relations: Option<crate::ast::OperatorJoinRelations>,
    pub args: Vec<ScalarExpr>,
    pub column_aliases: Vec<String>,
    pub column_types: Vec<String>,
}

/// The row-producing source below a query block.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum SourcePlan {
    /// Execution-scoped rows; never persisted as stored syntax or a reusable catalog plan.
    #[serde(skip)]
    #[doc(hidden)]
    RetainedRows(crate::ast::RetainedRowSource),
    Table {
        name: String,
        /// The statement's prepared view or folded CTE. Stored syntax never retains an execution-specific projection or folded value.
        #[serde(skip)]
        executable_query: Option<Box<QueryPlan>>,
        /// The original range names once a direct scan has bound its inputs
        /// to physical columns. Only the SQL rendering uses these aliases.
        #[serde(skip)]
        scan_column_aliases: Vec<String>,
        #[serde(default)]
        qualifier: crate::ast::TableQualifier,
        alias: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        column_aliases: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bound_columns: Option<Vec<String>>,
        #[serde(default = "default_include_descendants")]
        include_descendants: bool,
    },
    Join {
        /// Whether this Cartesian product retains a comma-separated source list.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        comma: bool,
        left: Box<SourcePlan>,
        right: Box<SourcePlan>,
        kind: crate::ast::JoinKind,
        on: Option<ScalarExpr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        using: Option<crate::ast::JoinUsing>,
        #[serde(default)]
        natural: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        column_aliases: Vec<String>,
        lateral: bool,
        #[serde(default)]
        strategy: JoinExecutionStrategy,
    },
    Values {
        /// Whether this range item may read preceding FROM items at its query level.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lateral: bool,
        rows: Vec<Vec<ScalarExpr>>,
        alias: Option<String>,
        column_aliases: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        internal_relation: Option<crate::ast::InternalRelationId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        internal_column_types: Vec<Option<crate::ast::ColumnType>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        internal_column_collations: Vec<Option<u32>>,
    },
    Function {
        name: crate::ast::CallName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding: Option<crate::ast::FunctionBinding>,
        #[serde(default)]
        output_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relations: Option<crate::ast::OperatorJoinRelations>,
        args: Vec<ScalarExpr>,
        alias: Option<String>,
        column_aliases: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ordinality: bool,
        column_types: Vec<String>,
    },
    FunctionGroup {
        functions: Vec<TableFunctionPlan>,
        alias: Option<String>,
        column_aliases: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ordinality: bool,
    },
    Subquery {
        /// Transient positional input capture for a lifted pure projection. Its attributes have no SQL-visible names and never enter stored syntax.
        #[serde(skip)]
        captured_output: Option<crate::ast::InternalRelationId>,
        /// Whether this range item may read preceding FROM items at its query level.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lateral: bool,
        body: Box<QueryPlan>,
        alias: Option<String>,
        column_aliases: Vec<String>,
    },
}

/// The SELECT-list phase chosen during lowering.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ComputePlan {
    Project,
    Aggregate,
    Window,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProjectionPlan {
    pub expr: ScalarExpr,
    pub alias: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OrderPlan {
    pub expr: ScalarExpr,
    pub descending: bool,
    pub nulls: Option<NullsOrder>,
}

/// Executable scalar IR plus every query-valued descendant it owns.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExpressionPlan {
    pub scalar: ScalarExpr,
    pub subqueries: Vec<QueryPlan>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AssignmentPlan {
    #[serde(rename = "column")]
    pub target: crate::ast::AssignmentTargets<ScalarExpr>,
    pub value: ScalarExpr,
}

impl AssignmentPlan {
    pub fn expressions(&self) -> impl Iterator<Item = &ScalarExpr> {
        self.expression_steps().flatten()
    }

    pub(super) fn expression_steps(&self) -> impl Iterator<Item = Option<&ScalarExpr>> {
        self.target
            .expression_steps()
            .chain(std::iter::once(Some(&self.value)))
    }

    pub fn expressions_mut(&mut self) -> impl Iterator<Item = &mut ScalarExpr> {
        self.target
            .expressions_mut()
            .chain(std::iter::once(&mut self.value))
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ViewCheckPlan {
    pub view: String,
    pub predicate: ScalarExpr,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ViewRuleReturningPlan {
    pub relation: String,
    pub target_qualifier: String,
    pub returning: Vec<ProjectionPlan>,
    pub aliases: crate::ast::ReturningAliases,
    pub subqueries: Vec<QueryPlan>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ViewRuleInsertPlan {
    pub relation: String,
    pub supplied_columns: Vec<String>,
    pub input_columns: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ViewRuleUpdatePlan {
    pub relation: String,
    pub assigned_columns: Vec<String>,
    pub input_columns: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InsertPlan {
    /// Domain defaults bound by prepared-statement rewrite. The session owns these expressions.
    #[serde(skip)]
    pub prepared_domain_defaults: crate::prepared::defaults::PreparedDomainDefaults,
    pub table: String,
    pub target_relation_bound: bool,
    /// Whether non-target relation references are stored catalog identities rather than names that must be resolved in the executing session.
    pub relations_bound: bool,
    /// Effective role used for non-target privilege checks in an internally rewritten statement.
    pub statement_privilege_subject: Option<RoleReference>,
    /// Effective role used only for privilege checks on an internally rewritten target relation.
    pub target_privilege_subject: Option<RoleReference>,
    pub target_qualifier: String,
    #[serde(default)]
    pub target_alias: Option<String>,
    pub include_descendants: bool,
    pub columns: Vec<crate::ast::AssignmentTarget<ScalarExpr>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overriding: Option<crate::ast::OverridingKind>,
    pub ctes: Vec<CTEPlan>,
    pub rows: Vec<Vec<ScalarExpr>>,
    pub source: Option<Box<QueryPlan>>,
    /// VALUES provenance and unresolved defaults survive attached rule inputs and automatic view rewrites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_values_input: Option<RuleValuesInput>,
    pub on_conflict: Option<ConflictPlan>,
    pub returning: Vec<ProjectionPlan>,
    pub returning_aliases: crate::ast::ReturningAliases,
    pub subqueries: Vec<QueryPlan>,
    pub view_checks: Vec<ViewCheckPlan>,
    pub view_rule_relations: Vec<String>,
    pub view_rule_insert_plans: Vec<ViewRuleInsertPlan>,
    pub view_rule_returning: Option<ViewRuleReturningPlan>,
}

/// The target values and private DEFAULT flags carried by a rewritten VALUES input.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RuleValuesInput {
    pub(crate) width: usize,
    pub(crate) inline: bool,
    pub(crate) defaults: Vec<usize>,
    pub(crate) unresolved: uqa_core::memory::OwnedSet<usize>,
    pub(crate) written: uqa_core::memory::OwnedSet<usize>,
}

impl RuleValuesInput {
    /// Whether any original VALUES row supplies a value other than DEFAULT at this position.
    pub fn has_written_value(&self, position: usize) -> bool {
        self.written.contains(&position)
    }

    pub fn is_inline(&self) -> bool {
        self.inline
    }

    /// Validate private rewrite fields before excluding them from INSERT target assignment.
    pub fn value_width(&self, source_width: usize) -> Result<usize, crate::SQLError> {
        let flags = if self.inline { 0 } else { self.defaults.len() };
        if source_width != self.width + flags {
            return Err(crate::SQLError::Internal(
                "rewritten VALUES input lost its target values or DEFAULT flags".into(),
            ));
        }
        Ok(self.width)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ConflictPlan {
    pub predicate: Option<Box<ScalarExpr>>,
    #[serde(default)]
    pub constraint: crate::ast::ConflictTargetConstraint,
    pub conflict_columns: Vec<String>,
    pub expressions: Vec<ScalarExpr>,
    pub action: ConflictActionPlan,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ConflictActionPlan {
    Nothing,
    Update {
        assignments: Vec<AssignmentPlan>,
        predicate: Option<Box<ScalarExpr>>,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UpdatePlan {
    /// Domain defaults bound by prepared-statement rewrite. The session owns these expressions.
    #[serde(skip)]
    pub prepared_domain_defaults: crate::prepared::defaults::PreparedDomainDefaults,
    pub table: String,
    pub target_relation_bound: bool,
    /// Whether non-target relation references are stored catalog identities rather than names that must be resolved in the executing session.
    pub relations_bound: bool,
    /// Effective role used for non-target privilege checks in an internally rewritten statement.
    pub statement_privilege_subject: Option<RoleReference>,
    /// Effective role used only for privilege checks on an internally rewritten target relation.
    pub target_privilege_subject: Option<RoleReference>,
    pub target_qualifier: String,
    #[serde(default)]
    pub target_alias: Option<String>,
    pub include_descendants: bool,
    pub assignments: Vec<AssignmentPlan>,
    pub predicate: Option<ScalarExpr>,
    pub ctes: Vec<CTEPlan>,
    pub source: Option<Box<SourcePlan>>,
    pub returning: Vec<ProjectionPlan>,
    pub returning_aliases: crate::ast::ReturningAliases,
    pub subqueries: Vec<QueryPlan>,
    pub view_checks: Vec<ViewCheckPlan>,
    pub view_rule_relations: Vec<String>,
    pub view_rule_update_plans: Vec<ViewRuleUpdatePlan>,
    pub view_rule_returning: Option<ViewRuleReturningPlan>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DeletePlan {
    pub table: String,
    pub target_relation_bound: bool,
    /// Whether non-target relation references are stored catalog identities rather than names that must be resolved in the executing session.
    pub relations_bound: bool,
    /// Effective role used for non-target privilege checks in an internally rewritten statement.
    pub statement_privilege_subject: Option<RoleReference>,
    /// Effective role used only for privilege checks on an internally rewritten target relation.
    pub target_privilege_subject: Option<RoleReference>,
    pub target_qualifier: String,
    #[serde(default)]
    pub target_alias: Option<String>,
    pub include_descendants: bool,
    pub predicate: Option<ScalarExpr>,
    pub ctes: Vec<CTEPlan>,
    pub source: Option<Box<SourcePlan>>,
    pub returning: Vec<ProjectionPlan>,
    pub returning_aliases: crate::ast::ReturningAliases,
    pub subqueries: Vec<QueryPlan>,
    pub view_rule_relations: Vec<String>,
    pub view_rule_returning: Option<ViewRuleReturningPlan>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MergePlan {
    /// Domain defaults bound by prepared-statement rewrite. The session owns these expressions.
    #[serde(skip)]
    pub prepared_domain_defaults: crate::prepared::defaults::PreparedDomainDefaults,
    #[serde(default)]
    pub ctes: Vec<CTEPlan>,
    pub target: String,
    /// Effective role used for non-target privilege checks in an internally rewritten statement.
    pub statement_privilege_subject: Option<RoleReference>,
    /// Effective role used only for privilege checks on an internally rewritten target relation.
    pub target_privilege_subject: Option<RoleReference>,
    pub target_qualifier: String,
    pub target_alias: Option<String>,
    pub include_descendants: bool,
    pub target_predicate: Option<ScalarExpr>,
    pub source: Box<SourcePlan>,
    pub join_condition: ScalarExpr,
    pub when_clauses: Vec<MergeWhenPlan>,
    pub returning: Vec<ProjectionPlan>,
    pub returning_aliases: crate::ast::ReturningAliases,
    pub subqueries: Vec<QueryPlan>,
    pub view_checks: Vec<ViewCheckPlan>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum MergeWhenPlan {
    UpdateMatched {
        condition: Option<ScalarExpr>,
        assignments: Vec<AssignmentPlan>,
    },
    DeleteMatched {
        condition: Option<ScalarExpr>,
    },
    UpdateNotMatchedBySource {
        condition: Option<ScalarExpr>,
        assignments: Vec<AssignmentPlan>,
    },
    DeleteNotMatchedBySource {
        condition: Option<ScalarExpr>,
    },
    InsertNotMatched {
        condition: Option<ScalarExpr>,
        columns: Vec<crate::ast::AssignmentTarget<ScalarExpr>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        overriding: Option<crate::ast::OverridingKind>,
        values: Vec<ScalarExpr>,
    },
    NothingMatched {
        condition: Option<ScalarExpr>,
    },
    NothingNotMatched {
        condition: Option<ScalarExpr>,
    },
    NothingNotMatchedBySource {
        condition: Option<ScalarExpr>,
    },
}

// Keep the plan name with the variant that owns it. Different payloads
// for the same command can declare a shared display name without changing
// their distinct wire variants.
macro_rules! command_plans {
    (
        $(#[$outer:meta])*
        pub enum CommandPlan {
            $(
                $(#[$attr:meta])*
                $variant:ident $(($payload:ty))? $({$($fields:tt)*})? $(=> $command:ident)?,
            )*
        }
    ) => {
        $(#[$outer])*
        pub enum CommandPlan {
            $(
                $(#[$attr])*
                $variant $(($payload))? $({$($fields)*})?,
            )*
        }

        impl CommandPlan {
            #[must_use]
            pub fn name(&self) -> &'static str {
                match self {
                    $(Self::$variant { .. } => command_plans!(@name $variant $(=> $command)?),)*
                }
            }
        }
    };
    (@name $variant:ident => $command:ident) => { stringify!($command) };
    (@name $variant:ident) => { stringify!($variant) };
}

command_plans! {
/// Non-query statement plans. Mutations own physical sources and scalar IR;
/// query-bearing catalog commands own explicit query children. Typed DDL and
/// procedural payloads contain catalog data, never a second SQL dispatcher.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum CommandPlan {
    CreateTable(Box<crate::ast::CreateTable>),
    CreateTableIfNotExists(crate::ast::DeferredCreateTable),
    CreateIndex(crate::ast::CreateIndex),
    RenameIndex(crate::ast::RenameIndexStmt),
    Insert(Box<InsertPlan>),
    Update(Box<UpdatePlan>),
    Delete(Box<DeletePlan>),
    Drop(crate::ast::DropStmt),
    AlterTable(Box<crate::ast::AlterTableStmt>),
    AlterView(crate::ast::AlterViewStmt),
    CreateView {
        name: String,
        column_names: Vec<String>,
        query: Box<QueryPlan>,
        or_replace: bool,
        persistence: crate::ast::RelationPersistence,
        options: Vec<(String, String)>,
    },
    CreateMaterializedView {
        name: String,
        #[serde(
            default,
            skip_serializing_if = "crate::ast::RelationPlacement::is_unspecified"
        )]
        placement: crate::ast::RelationPlacement,
        column_names: Vec<String>,
        if_not_exists: bool,
        with_no_data: bool,
        options: Vec<(String, String)>,
        query: Box<QueryPlan>,
    },
    RefreshMaterializedView {
        name: String,
        concurrently: bool,
        with_no_data: bool,
    },
    CreateSchema {
        name: Option<String>,
        if_not_exists: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authorization: Option<crate::ast::SchemaAuthorization>,
    },
    AlterSchemaOwner {
        name: String,
        new_owner: crate::ast::RoleSpecification,
    },
    RenameSchema {
        name: String,
        new_name: String,
    },
    Notify {
        channel: String,
        payload: String,
    },
    Listen {
        channel: String,
    },
    Unlisten {
        channel: Option<String>,
    },
    SetVariable {
        name: String,
        value: String,
        #[serde(default)]
        local: bool,
        #[serde(default)]
        is_default: bool,
    },
    ResetVariable {
        name: String,
    },
    ResetAllVariables,
    SetConstraints {
        constraints: Vec<crate::ast::SetConstraintName>,
        deferred: bool,
    },
    ShowVariable {
        name: String,
    },
    Discard {
        target: crate::ast::DiscardTarget,
    },
    Load {
        library: String,
    },
    Explain {
        #[serde(flatten)]
        options: crate::explain::ExplainOptions,
        body: Box<UnifiedPlan>,
        /// Inferred placeholders for an ordinary `GENERIC_PLAN` without host bindings.
        #[serde(skip)]
        unbound_parameters: Option<Vec<crate::SQLParam>>,
    },
    Analyze {
        table: Option<String>,
    },
    Vacuum(crate::ast::VacuumStmt),
    Cluster(crate::ast::ClusterStmt),
    Reindex(crate::ast::ReindexStmt),
    LockTable(crate::ast::LockTableStmt),
    Truncate {
        tables: Vec<crate::ast::TruncateTarget>,
        cascade: bool,
        restart_identity: bool,
    },
    Transaction(crate::ast::TransactionStmt),
    DeclareCursor {
        name: String,
        binary: bool,
        scroll: Option<bool>,
        hold: bool,
        query: Box<QueryPlan>,
    },
    FetchCursor(crate::ast::FetchCursorStmt),
    CloseCursor {
        name: Option<String>,
    },
    CreateSequence(crate::ast::CreateSequence),
    CreateDomain(Box<crate::ast::CreateDomain>),
    AlterDomain(crate::ast::AlterDomain),
    CreateShellType(String),
    CommentType(crate::ast::CommentType),
    CreateEnum(crate::ast::CreateEnum),
    CreateBaseType(crate::ast::CreateBaseType),
    CreateRange(crate::ast::CreateRange),
    CreateCompositeType(crate::ast::CreateCompositeType),
    AlterEnum(crate::ast::AlterEnum),
    AlterTypeObject(crate::ast::AlterTypeObject),
    GrantType(crate::ast::GrantTypeStmt),
    AlterSequence(crate::ast::AlterSequence),
    CreateTableAs {
        name: String,
        #[serde(
            default,
            skip_serializing_if = "crate::ast::RelationPlacement::is_unspecified"
        )]
        placement: crate::ast::RelationPlacement,
        if_not_exists: bool,
        column_names: Vec<String>,
        with_no_data: bool,
        /// Written as `SELECT ... INTO`, which `PostgreSQL` tags `SELECT INTO`.
        #[serde(default)]
        select_into: bool,
        persistence: crate::ast::RelationPersistence,
        on_commit: crate::ast::OnCommitAction,
        query: Box<QueryPlan>,
    },
    Prepare {
        name: String,
        #[serde(default)]
        parameter_types: Vec<crate::ast::ColumnType>,
        body: Box<UnifiedPlan>,
    },
    Execute {
        name: String,
        params: Vec<ExpressionPlan>,
    },
    Deallocate {
        name: Option<String>,
    },
    CreateForeignWrapper(crate::ast::CreateForeignWrapper),
    CreateForeignServer(crate::ast::CreateForeignServer),
    AlterForeignServer(crate::ast::AlterForeignServer),
    UserMapping(crate::ast::UserMappingStmt),
    GrantForeignUsage(crate::ast::GrantForeignUsageStmt),
    CreateForeignTable(crate::ast::CreateForeignTable),
    #[serde(alias = "CreateForeignTableIfNotExists")]
    CreateForeignTableDefinition(crate::ast::DeferredCreateForeignTable),
    AlterForeignTable(crate::ast::AlterForeignTableStmt),
    Merge(Box<MergePlan>),
    CreateFunction(Box<crate::ast::CreateFunction>),
    DropFunction(crate::ast::DropFunctionStmt),
    AlterRoutine(crate::ast::AlterRoutineStmt),
    AlterRoutineOwner(crate::ast::AlterRoutineOwnerStmt),
    RenameRoutine(crate::ast::RenameRoutineStmt),
    GrantRoutine(crate::ast::GrantRoutineStmt),
    GrantTable(crate::ast::GrantTableStmt),
    GrantSequence(crate::ast::GrantSequenceStmt),
    GrantDatabase(crate::ast::GrantDatabaseStmt),
    GrantSchema(crate::ast::GrantSchemaStmt),
    GrantRole(crate::ast::GrantRoleStmt),
    CreateRole(crate::ast::CreateRoleStmt),
    AlterRole(crate::ast::AlterRoleStmt),
    AlterRoleSetting(crate::ast::AlterRoleSettingStmt),
    RenameRole(crate::ast::RenameRoleStmt),
    DropRole(crate::ast::DropRoleStmt),
    AlterDefaultPrivileges(crate::ast::AlterDefaultPrivilegesStmt),
    DropOwned(crate::ast::DropOwnedStmt),
    CreateTrigger(crate::ast::CreateTrigger),
    DropTrigger(crate::ast::DropTrigger),
    CreateRule(crate::ast::CreateRule),
    RowPolicy(crate::ast::RowPolicyStmt),
    DropRule(crate::ast::DropRule),
    DoBlock {
        language: crate::catalog::languages::RoutineLanguage,
        body: String,
    },
    Call {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<crate::catalog::extensions::ModelProcedure>,
        args: Vec<ExpressionPlan>,
    },
    /// An empty prepared input, with neither rows nor a command completion tag.
    Empty,
    CreateCast(crate::ast::CreateCast),
    IndexSupport(crate::ast::IndexSupportCommand),
    CreateOperator(crate::ast::CreateOperator),
    CreateTransform(crate::ast::CreateTransform),
    DropCast(crate::ast::DropCast),
    AlterOperator(crate::ast::AlterOperator),
    DropOperator(crate::ast::DropOperator),
    DropTransform(crate::ast::DropTransform),
    SecurityLabel(crate::ast::SecurityLabelStmt),
    CommentObject(crate::ast::ObjectComment),
    TextSearch(crate::ast::TextSearchStmt),
    Collation(crate::ast::CollationStmt),
    EventTrigger(crate::ast::EventTriggerStmt),
    ReassignOwned(crate::ast::ReassignOwnedStmt),
    /// Explicit relation, inheritance and column selections for one ANALYZE command.
    AnalyzeTargets(Vec<crate::ast::VacuumTarget>) => Analyze,
    AnalyzeWithOptions {
        targets: Vec<crate::ast::VacuumTarget>,
        skip_locked: bool,
    } => Analyze,
    Statistics(crate::ast::StatisticsStmt),
    Extension(crate::ast::ExtensionStmt),
    Publication(crate::ast::PublicationStmt),
    Subscription(crate::ast::SubscriptionStmt),
}
}

/// Classification hook for engine-registered aggregate functions. Built-in
/// aggregates are always recognised; the callback extends that set without
/// making the planner depend on the engine.
pub trait AggregateClassifier {
    fn is_registered_aggregate(&self, name: &str) -> bool;

    /// Native catalogs override this observation to admit lookup scratch before allocation. External classifiers keep their existing callback boundary.
    fn is_registered_aggregate_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, crate::SQLError> {
        control.check()?;
        let registered = self.is_registered_aggregate(name);
        control.check()?;
        Ok(registered)
    }
}

impl<F> AggregateClassifier for F
where
    F: Fn(&str) -> bool,
{
    fn is_registered_aggregate(&self, name: &str) -> bool {
        self(name)
    }
}

pub(super) struct NoRegisteredAggregates;

impl AggregateClassifier for NoRegisteredAggregates {
    fn is_registered_aggregate(&self, _name: &str) -> bool {
        false
    }
}
