//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Internal SQL AST. Lifts the relevant subset of the `libpg_query`
//! protobuf tree into a Rust enum the compiler walks. Statements not
//! yet supported parse cleanly but compile to
//! [`crate::SQLError::Unsupported`].

use serde::{Deserialize, Serialize};

mod acl_role_specification;
mod array_access;
mod assignment_target;
mod command_tag;
mod composites;
mod constraints;
mod cte;
use uqa_sql_types::ast::definition_option;
mod domains;
mod enum_functions;
mod enums;
mod event_triggers;
mod events;
mod expressions;
mod foreign_wrappers;
mod from;
mod function_binding;
mod sql_value;
pub use sql_value::SQLValueExpression;
mod identity_sequence;
mod indexes;
use uqa_sql_types::ast::interval;
mod legacy_dispatch;
mod locking;
mod namespaces;
mod object_acl;
mod overriding;
mod pattern_operator;
mod query_input;
mod ranges;
pub(crate) use reference_name::PositionedName;
use uqa_sql_types::ast::reference_name;
mod referenced_partition;
mod relation_hierarchy;
mod relation_lifecycle;
mod retained_literal;
mod retained_rows;
pub use retained_literal::RetainedInputLiteral;
mod base_types;
mod casts;
mod collations;
mod extensions;
mod index_support;
mod operator_declarations;
mod publications;
mod role_specification;
mod routine_attributes;
mod routine_security;
mod routine_source;
mod routines;
mod row_policy;
mod security_labels;
mod sequence;
mod sequence_declaration;
mod statistics;
pub(crate) mod stored_input;
mod subscriptions;
mod table_alteration;
mod text_search;
mod transforms;
mod type_lifecycle;
mod type_privileges;
use uqa_sql_types::ast::types;

pub use acl_role_specification::RoleRecipient;
pub use array_access::{
    validate_array_dimensions, ArrayAccess, ArraySliceBounds, MAX_ARRAY_SUBSCRIPT_DIMENSIONS,
};
pub use assignment_target::{
    AssignmentBinding, AssignmentPathStep, AssignmentStep, AssignmentTarget, AssignmentTargets,
    MultipleAssignmentTargets,
};
pub use base_types::{BaseTypeAttribute, BaseTypeOption, CreateBaseType};
pub use casts::*;
pub use collations::{AlterCollationAction, CollationOption, CollationStmt};
pub use command_tag::CommandTag;
pub use composites::*;
pub use constraints::*;
pub use cte::*;
pub use definition_option::{DefinitionOption, DefinitionOptionValue};
pub use domains::*;
pub use enum_functions::EnumFunctionOperation;
pub use enums::*;
pub use event_triggers::{EventTriggerFilter, EventTriggerStmt};
pub use events::*;
pub use expressions::*;
pub use extensions::ExtensionStmt;
pub use foreign_wrappers::*;
pub use from::*;
pub use function_binding::*;
pub use identity_sequence::{DeferredSQLError, IdentitySequenceDeclaration, IdentitySequenceName};
pub use index_support::*;
pub use indexes::*;
pub use interval::*;
pub use locking::*;
pub use namespaces::*;
pub use object_acl::ObjectACLEntry;
pub use operator_declarations::*;
pub use overriding::OverridingKind;
pub use pattern_operator::PatternOperator;
pub use publications::{
    PublicationChange, PublicationMember, PublicationOptions, PublicationParameters,
    PublicationStmt, PublishedActions,
};
pub use ranges::*;
pub use reference_name::{CallName, ColumnQualification, ReferenceName, TableQualifier};
pub use referenced_partition::ReferencedPartitionConstraint;
pub use relation_hierarchy::*;
pub use relation_lifecycle::*;
pub use retained_rows::RetainedRowSource;
pub use role_specification::RoleSpecification;
pub use routine_attributes::*;
pub use routine_security::*;
pub use routine_source::RoutineBodyOrigin;
pub use routines::*;
pub use row_policy::{RowPolicyAction, RowPolicyClauses, RowPolicyStmt};
pub use security_labels::{
    CatalogObjectTarget, ObjectComment, SecurityLabelStmt, SecurityLabelTarget,
};
pub use sequence::*;
pub use sequence_declaration::{SequenceDeclaration, SequenceOptionValue};
pub use statistics::{AlterStatisticsAction, StatisticsKind, StatisticsSelection, StatisticsStmt};
pub use subscriptions::{
    SubscriptionAction, SubscriptionOptions, SubscriptionSlot, SubscriptionStmt, SubscriptionStream,
};
pub use table_alteration::*;
pub use text_search::*;
pub use transforms::*;
pub use type_lifecycle::*;
pub use type_privileges::*;
pub use types::*;
/// The original public name for a GRANT or REVOKE recipient.
pub use RoleRecipient as ACLRoleSpecification;

const fn default_include_descendants() -> bool {
    true
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GeneratedColumnKind {
    Virtual,
    Stored,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedColumn {
    pub kind: GeneratedColumnKind,
    pub expression: Box<Expr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub function_dependencies: Vec<GeneratedFunctionDependency>,
}

/// The first explicit ordering clause on a key. Access methods that do
/// not order keys reject even an explicitly written default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexOrderingClause {
    Direction,
    Nulls,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexColumnOrder {
    pub descending: bool,
    pub nulls_first: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collation_oid: Option<u32>,
    /// The index ordering differs from the collation of the column or stored expression.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overrides_collation: bool,
    /// The selected access method class. Rebuilds retain this identity across renames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_class_oid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordering_clause: Option<IndexOrderingClause>,
}

#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexBuildMode {
    #[default]
    Ordinary,
    Concurrent,
}

impl IndexBuildMode {
    /// A session-local table has no concurrent readers or writers in another backend.
    pub const fn for_table(self, persistence: RelationPersistence) -> Self {
        match persistence {
            RelationPersistence::Temporary => Self::Ordinary,
            _ => self,
        }
    }

    pub const fn concurrent(self) -> bool {
        matches!(self, Self::Concurrent)
    }
}

impl From<bool> for IndexBuildMode {
    fn from(concurrent: bool) -> Self {
        if concurrent {
            Self::Concurrent
        } else {
            Self::Ordinary
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateIndex {
    #[serde(default)]
    pub mode: IndexBuildMode,
    #[serde(default)]
    pub included_columns: Vec<String>,
    #[serde(default)]
    pub column_order: Vec<IndexColumnOrder>,
    #[serde(default)]
    pub predicate: Option<Box<Expr>>,
    pub name: Option<String>,
    pub table: String,
    /// `gin`, `btree`, `ivf`, `hnsw`, `rtree`, ...
    pub access_method: String,
    pub columns: Vec<IndexKey>,
    #[serde(default)]
    pub unique: bool,
    #[serde(default)]
    pub nulls_not_distinct: bool,
    /// `CREATE INDEX IF NOT EXISTS`.
    pub if_not_exists: bool,
    /// Storage parameters from `WITH (k = v, ...)`. Stored verbatim;
    /// known keys (`analyzer`, `lists`, `probes`, ...)
    /// are interpreted by the engine.
    pub options: Vec<(String, String)>,
    /// Explicit option namespaces retained for declaration-time validation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub option_namespaces: Vec<String>,
    /// Explicit names attached to index keys, resolved against the definition namespace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_collations: Vec<Option<String>>,
    /// Qualified operator class names on unbound keys, in declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_operator_classes: Vec<Option<String>>,
    /// Names assigned to key and INCLUDE attributes from the original parser nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attribute_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropStmt {
    pub kind: DropKind,
    pub names: Vec<String>,
    pub if_exists: bool,
    pub cascade: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DropKind {
    ForeignWrapper,
    Table,
    ForeignTable,
    Index,
    View,
    MaterializedView,
    Schema,
    Sequence,
    Domain,
    /// `DROP TYPE`, which removes user-defined types of every implemented kind.
    Type,
    ForeignServer,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InsertStmt {
    pub table: String,
    /// Whether `table` is a stored catalog identity rather than a name to resolve in the executing session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub target_relation_bound: bool,
    /// SQL-visible target relation name: explicit alias, otherwise the local relation name.
    pub target_qualifier: String,
    /// The alias written for the target relation, which deparsing prints even when it equals the relation's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_alias: Option<String>,
    #[serde(default = "default_include_descendants")]
    pub include_descendants: bool,
    pub columns: Vec<AssignmentTarget>,
    /// `OVERRIDING SYSTEM VALUE` or `OVERRIDING USER VALUE`; `None` without the clause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overriding: Option<OverridingKind>,
    /// Common table expressions defined with `WITH [RECURSIVE] ...`.
    pub with: Vec<CTE>,
    /// Inline `VALUES (...) (...)` rows. `DEFAULT VALUES` is represented by one empty row; the vector itself is empty only for `INSERT ... SELECT`, whose query is in `select_source`.
    pub rows: Vec<Vec<ValueExpr>>,
    /// Populated when the statement is `INSERT INTO t (...) SELECT ...`.
    /// The engine materialises the inner select first and then writes
    /// each row through the standard INSERT path.
    pub select_source: Option<Box<SelectStmt>>,
    /// `ON CONFLICT (...) DO ...` clause. `None` for plain
    /// `INSERT INTO ... VALUES ...` without conflict handling.
    pub on_conflict: Option<OnConflict>,
    /// `RETURNING ...` projection list. Empty when absent.
    pub returning: Vec<Projection>,
    /// `PostgreSQL` 18 names for the old and new row images visible to
    /// `RETURNING`. The defaults are `old` and `new`.
    pub returning_aliases: ReturningAliases,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturningAliases {
    pub old: String,
    pub new: String,
    #[serde(default)]
    pub old_explicit: bool,
    #[serde(default)]
    pub new_explicit: bool,
}

impl Default for ReturningAliases {
    fn default() -> Self {
        Self {
            old: "old".into(),
            new: "new".into(),
            old_explicit: false,
            new_explicit: false,
        }
    }
}

/// A named constraint or the per-attribute collation and operator class restrict the arbiter. Unqualified targets retain their original null encoding.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConflictTargetConstraint {
    #[default]
    Unqualified,
    Named(String),
    /// One optional collation per inference expression, in written order.
    Collations(Vec<Option<String>>),
    Qualified {
        collations: Vec<Option<String>>,
        classes: Vec<Option<String>>,
    },
}

impl ConflictTargetConstraint {
    #[must_use]
    pub fn operator_class(&self, position: usize) -> Option<&str> {
        match self {
            Self::Qualified { classes, .. } => classes.get(position)?.as_deref(),
            _ => None,
        }
    }
    #[must_use]
    pub fn collation(&self, position: usize) -> Option<&str> {
        match self {
            Self::Collations(names)
            | Self::Qualified {
                collations: names, ..
            } => names.get(position)?.as_deref(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OnConflict {
    #[serde(default)]
    pub predicate: Option<Box<Expr>>,
    #[serde(default)]
    pub constraint: ConflictTargetConstraint,
    /// Conflict target columns parsed from the `ON CONFLICT (col, ...)`
    /// list. Empty when the clause uses `ON CONFLICT DO NOTHING` with
    /// no target.
    pub conflict_columns: Vec<String>,
    #[serde(default)]
    pub expressions: Vec<Expr>,
    pub action: OnConflictAction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OnConflictAction {
    /// `DO NOTHING` -- skip conflicting rows silently.
    Nothing,
    /// `DO UPDATE SET col = expr [, ...] [WHERE pred]` -- apply the
    /// listed assignments to the existing row when the conflict
    /// target matches.
    Update {
        assignments: Vec<(AssignmentTargets, Expr)>,
        r#where: Option<Box<Expr>>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelectStmt {
    /// Named declarations followed by deduplicated anonymous specifications, in analysis order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<WindowDefinition>,
    pub projections: Vec<Projection>,
    /// Rows owned by a `VALUES` query body. `PostgreSQL` represents `VALUES`
    /// through the same query node used for `SELECT`, so nested query bodies
    /// such as CTEs and set-operation branches must retain them here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<Vec<Expr>>,
    pub from: Option<FromClause>,
    pub r#where: Option<Expr>,
    pub group_by: Vec<Expr>,
    /// Expanded GROUPING SETS / ROLLUP / CUBE specification. When
    /// non-empty the executor produces one row per grouping set;
    /// `group_by` is treated as a single grouping set in that case.
    /// Each inner Vec lists the grouping-key expressions for that
    /// set (an empty inner Vec means the global grand-total bucket).
    pub grouping_sets: Vec<Vec<Expr>>,
    /// `GROUP BY DISTINCT` -- remove duplicate grouping sets after grouping expressions have been resolved against their input types.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub group_distinct: bool,
    /// `HAVING <expr>`. Evaluated against each aggregated row and
    /// filters out groups whose predicate is falsy. Mirrors PG's
    /// `havingClause`.
    pub having: Option<Expr>,
    pub order_by: Vec<OrderBy>,
    /// `LIMIT <expr>`. Stored as an expression so `LIMIT $1` and any
    /// other constant-folding integer expression resolves at execute
    /// time. `None` means no LIMIT clause was supplied.
    pub limit: Option<Expr>,
    /// `FETCH ... WITH TIES`. The row-count expression remains in [`Self::limit`]; this flag extends the boundary through every row whose complete `ORDER BY` key equals the last requested row.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub with_ties: bool,
    /// `OFFSET <expr>`. Same shape as [`SelectStmt::limit`].
    pub offset: Option<Expr>,
    /// Common table expressions defined with `WITH [RECURSIVE] ...`.
    pub with: Vec<CTE>,
    /// Optional set operation: `Some` for UNION / INTERSECT / EXCEPT.
    /// Parsed statements carry both operands in [`SetOp`]; `left` remains
    /// optional only for backward-compatible deserialization.
    pub set_op: Option<Box<SetOp>>,
    /// `SELECT DISTINCT` -- de-duplicate the final result rows. Set by
    /// the compiler whenever the parsed `distinct_clause` is non-empty.
    pub distinct: bool,
    /// `SELECT DISTINCT ON (<expr>, ...)` keys. Empty for plain
    /// `SELECT DISTINCT`.
    pub distinct_on: Vec<Expr>,
    /// `FOR { UPDATE | NO KEY UPDATE | SHARE | KEY SHARE }` row-locking clauses, in source order. Empty when the query does not lock rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locking: Vec<LockingClause>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetOp {
    pub kind: SetOpKind,
    pub all: bool,
    /// Explicit left-hand subtree. Parsed set operations are left-associative,
    /// so a chain such as `a UNION b UNION c` carries `(a UNION b)` here
    /// instead of flattening it back to only `a`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<Box<SelectStmt>>,
    pub right: SelectStmt,
    /// `ORDER BY` applied to the combined `lhs <op> rhs` result.
    /// Distinct from the LHS / RHS branches' own `ORDER BY`.
    pub combined_order_by: Vec<OrderBy>,
    /// `LIMIT` applied to the combined result. `None` means no
    /// outer LIMIT clause was supplied.
    pub combined_limit: Option<Expr>,
    /// Whether the combined set-operation limit is `FETCH ... WITH TIES`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub combined_with_ties: bool,
    /// `OFFSET` applied to the combined result.
    pub combined_offset: Option<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetOpKind {
    Union,
    Intersect,
    Except,
}

/// `DISCARD` target. Mirrors `PostgreSQL`'s `DiscardMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiscardTarget {
    All,
    Plans,
    Sequences,
    Temp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateStmt {
    pub table: String,
    /// Whether `table` is a stored catalog identity rather than a name to resolve in the executing session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub target_relation_bound: bool,
    pub target_qualifier: String,
    /// The alias written for the target relation, which deparsing prints even when it equals the relation's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_alias: Option<String>,
    #[serde(default = "default_include_descendants")]
    pub include_descendants: bool,
    pub assignments: Vec<(AssignmentTargets, Expr)>,
    pub r#where: Option<Expr>,
    /// Common table expressions defined with `WITH [RECURSIVE] ...`.
    pub with: Vec<CTE>,
    /// `UPDATE t SET ... FROM other [JOIN ...]` -- the engine joins
    /// the target with this clause before applying the assignments.
    pub from: Option<FromClause>,
    /// `RETURNING ...` projection list. Empty when absent.
    pub returning: Vec<Projection>,
    pub returning_aliases: ReturningAliases,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeleteStmt {
    pub table: String,
    /// Whether `table` is a stored catalog identity rather than a name to resolve in the executing session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub target_relation_bound: bool,
    pub target_qualifier: String,
    /// The alias written for the target relation, which deparsing prints even when it equals the relation's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_alias: Option<String>,
    #[serde(default = "default_include_descendants")]
    pub include_descendants: bool,
    pub r#where: Option<Expr>,
    /// Common table expressions defined with `WITH [RECURSIVE] ...`.
    pub with: Vec<CTE>,
    /// `DELETE FROM t USING other [JOIN ...]` -- the engine joins
    /// the target with this clause and deletes target rows whose
    /// joined image satisfies WHERE.
    pub using: Option<FromClause>,
    /// `RETURNING ...` projection list. Empty when absent.
    pub returning: Vec<Projection>,
    pub returning_aliases: ReturningAliases,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetConstraintName {
    pub catalog: Option<String>,
    pub schema: Option<String>,
    pub name: String,
}

/// The qualified catalog name shared by constraint selection and policy commands. Its stored representation and decoding diagnostics use the original public declaration.
pub use SetConstraintName as CatalogObjectName;

impl CatalogObjectName {
    /// Resolve the database component when the statement opens its target relation.
    pub fn local_relation_name(&self) -> Result<String, crate::SQLError> {
        crate::compiler::local_relation_name(
            self.catalog.as_deref().unwrap_or_default(),
            self.schema.as_deref().unwrap_or_default(),
            &self.name,
        )
    }
}

/// Target declared by REINDEX. Resolve object identities with the session search path at execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReindexTarget {
    Index(CatalogObjectName),
    Table(CatalogObjectName),
    Schema(String),
    Database { name: Option<String> },
    System { name: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReindexStmt {
    pub target: ReindexTarget,
    pub mode: IndexBuildMode,
    pub verbose: bool,
    pub tablespace: Option<String>,
}

/// A named or database-wide heap rewrite. Resolve the requested index in the locked table's namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterStmt {
    pub relation: Option<CatalogObjectName>,
    pub index: Option<String>,
    pub verbose: bool,
}

/// One parser-normalized `VACUUM` option. Execution validates options before rejecting transaction blocks, then resolves relation targets, matching `PostgreSQL`'s diagnostic order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VacuumOption {
    pub name: String,
    pub value: Option<VacuumOptionValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VacuumOptionValue {
    Boolean(bool),
    Integer(i32),
    String(String),
}

/// One relation (and optional ANALYZE column list) named by `VACUUM`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VacuumTarget {
    pub catalog: Option<String>,
    pub table: String,
    #[serde(default = "default_include_descendants")]
    pub include_descendants: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<String>,
}

impl VacuumTarget {
    /// Keep the requested search-path name until the maintenance lock has been acquired.
    pub fn local_relation_name(&self) -> Result<&str, crate::SQLError> {
        crate::compiler::check_relation_database(
            self.catalog.as_deref().unwrap_or_default(),
            &self.table,
        )?;
        Ok(&self.table)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VacuumStmt {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<VacuumOption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<VacuumTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Statement {
    CreateDomain(CreateDomain),
    AlterDomain(AlterDomain),
    CreateShellType(String),
    CommentType(CommentType),
    CreateEnum(CreateEnum),
    CreateBaseType(CreateBaseType),
    CreateRange(CreateRange),
    CreateCompositeType(CreateCompositeType),
    AlterEnum(AlterEnum),
    AlterTypeObject(AlterTypeObject),
    GrantType(GrantTypeStmt),
    CreateTable(CreateTable),
    CreateTableIfNotExists(DeferredCreateTable),
    CreateIndex(CreateIndex),
    RenameIndex(RenameIndexStmt),
    Insert(InsertStmt),
    /// `SelectStmt` is the largest variant by far (CTEs + set-ops + n-ary
    /// expression trees), so we box it to keep the enum's stack footprint
    /// proportional to the smaller variants.
    Select(Box<SelectStmt>),
    Update(UpdateStmt),
    Delete(DeleteStmt),
    Drop(DropStmt),
    AlterTable(AlterTableStmt),
    AlterForeignTable(AlterForeignTableStmt),
    AlterView(AlterViewStmt),
    /// `CREATE [OR REPLACE] VIEW name [(column_name, ...)] AS SELECT ...`. The body is the underlying `SelectStmt`; views are materialised lazily on every reference (no row caching).
    CreateView {
        name: String,
        #[serde(default)]
        column_names: Vec<String>,
        body: Box<SelectStmt>,
        or_replace: bool,
        #[serde(default)]
        persistence: RelationPersistence,
        /// Validated `PostgreSQL` view reloptions in declaration order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<(String, String)>,
    },
    /// `CREATE MATERIALIZED VIEW ... AS SELECT ... [WITH [NO] DATA]`.
    CreateMaterializedView {
        name: String,
        #[serde(default, skip_serializing_if = "RelationPlacement::is_unspecified")]
        placement: RelationPlacement,
        #[serde(default)]
        column_names: Vec<String>,
        #[serde(default)]
        if_not_exists: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        with_no_data: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<(String, String)>,
        body: Box<SelectStmt>,
    },
    /// `REFRESH MATERIALIZED VIEW [CONCURRENTLY] name [WITH [NO] DATA]`.
    RefreshMaterializedView {
        name: String,
        concurrently: bool,
        with_no_data: bool,
    },
    /// `CREATE SCHEMA [IF NOT EXISTS] [name] [AUTHORIZATION role]`; an omitted name binds to the resolved owner.
    CreateSchema {
        name: Option<String>,
        if_not_exists: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authorization: Option<SchemaAuthorization>,
    },
    AlterSchemaOwner {
        name: String,
        new_owner: RoleSpecification,
    },
    /// `ALTER SCHEMA name RENAME TO new_name` keeps the namespace's identity and privileges under the new name; every object it holds follows.
    RenameSchema {
        name: String,
        new_name: String,
    },
    /// `NOTIFY channel [, 'payload']` queues one asynchronous notification for delivery when the outer transaction commits.
    Notify {
        channel: String,
        payload: String,
    },
    /// `LISTEN channel` transactionally subscribes the current SQL session.
    Listen {
        channel: String,
    },
    /// `UNLISTEN channel | *` transactionally removes one or every subscription. `None` represents `*`.
    Unlisten {
        channel: Option<String>,
    },
    /// `SET <name> [TO|=] <value>` - runtime parameter assignment.
    /// The engine gives `search_path` resolution semantics and stores other
    /// parameters in the logical session for subsequent `SHOW` statements.
    SetVariable {
        name: String,
        value: String,
        #[serde(default)]
        local: bool,
        #[serde(default)]
        is_default: bool,
    },
    /// `RESET <name>` restores one runtime parameter to its session default.
    ResetVariable {
        name: String,
    },
    /// `RESET ALL` restores every resettable runtime parameter.
    ResetAllVariables,
    /// `SET CONSTRAINTS { ALL | name [, ...] } { DEFERRED | IMMEDIATE }`. An empty constraint list represents `ALL`; qualified names retain their SQL spelling so execution can apply schema-search semantics.
    SetConstraints {
        constraints: Vec<SetConstraintName>,
        deferred: bool,
    },
    /// `SHOW <variable>` - return the runtime parameter as one
    /// `(name -> value)` row.
    ShowVariable {
        name: String,
    },
    /// `DISCARD [ALL|PLANS|SEQUENCES|TEMP|TEMPORARY]` - clear session state.
    /// The engine resets session variables, prepared statements, sequence state, and the current session's temporary relations as requested.
    Discard {
        target: DiscardTarget,
    },
    /// `LOAD 'library'` - load a shared library into the session. The
    /// engine embeds its extension surface, so libraries it provides
    /// natively (Apache AGE) load as no-ops and unknown libraries fail
    /// like a missing `$libdir` file.
    Load {
        library: String,
    },
    /// `EXPLAIN ...`. Carries the inner statement so the engine can
    /// emit the planner output.
    Explain {
        #[serde(flatten)]
        options: crate::explain::ExplainOptions,
        body: Box<Statement>,
    },
    /// `ANALYZE [table]`. The engine refreshes per-column statistics
    /// for cardinality estimation; the AST simply records the target.
    Analyze {
        table: Option<String>,
    },
    /// `VACUUM [options] [relations]`. Execution validates options, rejects transaction blocks, then resolves targets and dispatches storage maintenance in `PostgreSQL` order.
    Vacuum(VacuumStmt),
    Cluster(ClusterStmt),
    Reindex(ReindexStmt),
    /// `LOCK [TABLE] [ONLY] name [IN mode MODE] [NOWAIT]`.
    LockTable(LockTableStmt),
    /// `TRUNCATE TABLE t1, t2 ...`. Wipes the listed table hierarchies unless
    /// a target uses `ONLY`.
    Truncate {
        tables: Vec<TruncateTarget>,
        cascade: bool,
        #[serde(default)]
        restart_identity: bool,
    },
    /// `BEGIN` / `COMMIT` / `ROLLBACK` / `SAVEPOINT name`.
    Transaction(TransactionStmt),
    /// `DECLARE name [BINARY] [SCROLL] CURSOR [WITH HOLD] FOR query`.
    DeclareCursor(DeclareCursorStmt),
    /// `FETCH` or `MOVE` over a named SQL cursor.
    FetchCursor(FetchCursorStmt),
    /// `CLOSE name` or `CLOSE ALL`. `None` represents `ALL`.
    CloseCursor {
        name: Option<String>,
    },
    /// `CREATE SEQUENCE name [START n] [INCREMENT n]`.
    CreateSequence(CreateSequence),
    /// `ALTER SEQUENCE name [RESTART [WITH n]] [INCREMENT [BY] n]
    /// [START [WITH] n]`.
    AlterSequence(AlterSequence),
    /// `CREATE TABLE name AS SELECT ...`.
    CreateTableAs {
        name: String,
        #[serde(default, skip_serializing_if = "RelationPlacement::is_unspecified")]
        placement: RelationPlacement,
        if_not_exists: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        column_names: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        with_no_data: bool,
        /// Written as `SELECT ... INTO`, which `PostgreSQL` tags `SELECT INTO`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        select_into: bool,
        #[serde(default)]
        persistence: RelationPersistence,
        #[serde(default)]
        on_commit: OnCommitAction,
        body: Box<SelectStmt>,
    },
    /// `PREPARE name AS <inner>`.
    Prepare {
        name: String,
        #[serde(default)]
        parameter_types: Vec<ColumnType>,
        body: Box<Statement>,
    },
    /// `EXECUTE name (param1, param2, ...)`.
    Execute {
        name: String,
        params: Vec<Expr>,
    },
    /// `DEALLOCATE name | DEALLOCATE ALL`. `None` means ALL.
    Deallocate {
        name: Option<String>,
    },
    /// `SELECT * FROM (VALUES ...) [AS alias]` -- a standalone VALUES
    /// statement (also reachable from a SET-OP body).
    Values {
        rows: Vec<Vec<Expr>>,
    },
    /// `CREATE FOREIGN DATA WRAPPER name [HANDLER ...] [VALIDATOR ...] [OPTIONS ...]`.
    CreateForeignWrapper(CreateForeignWrapper),
    /// `CREATE SERVER name FOREIGN DATA WRAPPER type OPTIONS (...)`.
    CreateForeignServer(CreateForeignServer),
    /// Change a foreign server version or its ordered options.
    AlterForeignServer(AlterForeignServer),
    /// Create, alter or drop the current, named or PUBLIC user mapping for a foreign server.
    UserMapping(UserMappingStmt),
    GrantForeignUsage(GrantForeignUsageStmt),
    /// `CREATE FOREIGN TABLE name (...) SERVER server OPTIONS (...)`.
    CreateForeignTable(CreateForeignTable),
    /// A SQL foreign-table definition retains its original declaration until execution checks its creation namespace.
    #[serde(alias = "CreateForeignTableIfNotExists")]
    CreateForeignTableDefinition(DeferredCreateForeignTable),
    /// `MERGE INTO target USING source ON cond WHEN MATCHED THEN ...
    /// WHEN NOT MATCHED THEN ...`. SQL:2003 conditional UPSERT.
    Merge(MergeStmt),
    /// `CREATE [OR REPLACE] FUNCTION | PROCEDURE ...`. Boxed: the
    /// definition (parameters + body source) dwarfs other variants.
    CreateFunction(Box<CreateFunction>),
    /// `DROP FUNCTION | PROCEDURE [IF EXISTS] name[(args)] [, ...]`.
    DropFunction(DropFunctionStmt),
    /// `ALTER FUNCTION | PROCEDURE | ROUTINE name[(input_types)]` volatility and null-input attributes.
    AlterRoutine(AlterRoutineStmt),
    AlterRoutineOwner(AlterRoutineOwnerStmt),
    RenameRoutine(RenameRoutineStmt),
    GrantRoutine(GrantRoutineStmt),
    GrantTable(GrantTableStmt),
    GrantSequence(GrantSequenceStmt),
    GrantDatabase(GrantDatabaseStmt),
    GrantSchema(GrantSchemaStmt),
    GrantRole(GrantRoleStmt),
    CreateRole(CreateRoleStmt),
    AlterRole(AlterRoleStmt),
    AlterRoleSetting(AlterRoleSettingStmt),
    RenameRole(RenameRoleStmt),
    DropRole(DropRoleStmt),
    AlterDefaultPrivileges(AlterDefaultPrivilegesStmt),
    DropOwned(DropOwnedStmt),
    /// `CREATE [OR REPLACE] TRIGGER ... ON relation`.
    CreateTrigger(CreateTrigger),
    /// `DROP TRIGGER [IF EXISTS] name ON relation`.
    DropTrigger(DropTrigger),
    /// `CREATE [OR REPLACE] RULE ... ON relation`.
    CreateRule(CreateRule),
    RowPolicy(RowPolicyStmt),
    /// `DROP RULE [IF EXISTS] name ON relation`.
    DropRule(DropRule),
    /// `DO [LANGUAGE lang] $$ ... $$` - anonymous code block.
    DoBlock {
        language: crate::catalog::languages::RoutineLanguage,
        body: String,
    },
    /// `CALL proc(args)` - procedure invocation. `OUT` / `INOUT`
    /// parameters shape the result row.
    Call {
        name: String,
        args: Vec<Expr>,
    },
    /// Empty input retained by host preparation. Ordinary batch parsing returns no statements for this input.
    Empty,
    CreateCast(CreateCast),
    IndexSupport(IndexSupportCommand),
    CreateOperator(CreateOperator),
    CreateTransform(CreateTransform),
    DropCast(DropCast),
    AlterOperator(AlterOperator),
    DropOperator(DropOperator),
    DropTransform(DropTransform),
    SecurityLabel(SecurityLabelStmt),
    CommentObject(ObjectComment),
    TextSearch(TextSearchStmt),
    Collation(CollationStmt),
    EventTrigger(EventTriggerStmt),
    ReassignOwned(ReassignOwnedStmt),
    /// Explicit relation, inheritance and column selections for one ANALYZE command.
    AnalyzeTargets(Vec<VacuumTarget>),
    AnalyzeWithOptions {
        targets: Vec<VacuumTarget>,
        skip_locked: bool,
    },
    Statistics(StatisticsStmt),
    Extension(ExtensionStmt),
    Publication(PublicationStmt),
    Subscription(SubscriptionStmt),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TruncateTarget {
    pub table: String,
    #[serde(default = "default_include_descendants")]
    pub include_descendants: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeTargetColumnBinding {
    pub object_id: [u8; 16],
    /// Original target position for reconstructing a removed attribute's catalog name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute_number: Option<i16>,
    /// Domain identities used by non-DEFAULT assignment coercions, including after target deletion.
    #[serde(default, skip_serializing_if = "uqa_core::memory::OwnedSet::is_empty")]
    pub domain_dependencies: uqa_core::memory::OwnedSet<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeStmt {
    #[serde(default)]
    pub with: Vec<CTE>,
    pub target: String,
    pub target_qualifier: String,
    pub target_alias: Option<String>,
    /// Creation-bound write targets in a stored body. Removed identities retain their expressions and dependencies but receive no writes.
    #[serde(default, skip_serializing_if = "uqa_core::memory::OwnedMap::is_empty")]
    pub target_column_bindings: uqa_core::memory::OwnedMap<String, MergeTargetColumnBinding>,
    #[serde(default = "default_include_descendants")]
    pub include_descendants: bool,
    pub source: FromClause,
    pub join_condition: Expr,
    pub when_clauses: Vec<MergeWhen>,
    /// `MERGE ... RETURNING ...` projection list. Empty when absent.
    pub returning: Vec<Projection>,
    pub returning_aliases: ReturningAliases,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MergeWhen {
    /// `WHEN MATCHED [AND <cond>] THEN UPDATE SET ...`.
    UpdateMatched {
        condition: Option<Expr>,
        assignments: Vec<(AssignmentTargets, Expr)>,
    },
    /// `WHEN MATCHED [AND <cond>] THEN DELETE`.
    DeleteMatched { condition: Option<Expr> },
    /// `WHEN NOT MATCHED BY SOURCE [AND <cond>] THEN UPDATE SET ...`.
    UpdateNotMatchedBySource {
        condition: Option<Expr>,
        assignments: Vec<(AssignmentTargets, Expr)>,
    },
    /// `WHEN NOT MATCHED BY SOURCE [AND <cond>] THEN DELETE`.
    DeleteNotMatchedBySource { condition: Option<Expr> },
    /// `WHEN NOT MATCHED [AND <cond>] THEN INSERT (cols) [OVERRIDING ...] VALUES (vals)`.
    InsertNotMatched {
        condition: Option<Expr>,
        columns: Vec<AssignmentTarget>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        overriding: Option<OverridingKind>,
        values: Vec<Expr>,
    },
    /// `WHEN MATCHED [AND <cond>] THEN DO NOTHING`.
    NothingMatched { condition: Option<Expr> },
    /// `WHEN NOT MATCHED [AND <cond>] THEN DO NOTHING`.
    NothingNotMatched { condition: Option<Expr> },
    /// `WHEN NOT MATCHED BY SOURCE [AND <cond>] THEN DO NOTHING`.
    NothingNotMatchedBySource { condition: Option<Expr> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateForeignServer {
    pub name: String,
    pub fdw_type: String,
    #[serde(default)]
    pub server_type: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    pub options: Vec<(String, String)>,
    pub if_not_exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlterForeignServer {
    pub name: String,
    pub version: ForeignServerVersion,
    pub options: Vec<ForeignOptionChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_owner: Option<RoleSpecification>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserMappingStmt {
    pub role: RoleRecipient,
    pub server: String,
    pub action: UserMappingAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserMappingAction {
    Create {
        options: Vec<(String, String)>,
        if_not_exists: bool,
    },
    Alter {
        options: Vec<ForeignOptionChange>,
    },
    Drop {
        if_exists: bool,
    },
}

impl UserMappingAction {
    pub(crate) fn command_tag(&self) -> &'static str {
        self.resolved_tag().name()
    }

    pub(crate) const fn resolved_tag(&self) -> CommandTag {
        match self {
            Self::Create { .. } => CommandTag::CreateUserMapping,
            Self::Alter { .. } => CommandTag::AlterUserMapping,
            Self::Drop { .. } => CommandTag::DropUserMapping,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForeignServerVersion {
    Unchanged,
    Set(String),
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForeignOptionChange {
    Add { name: String, value: String },
    Set { name: String, value: String },
    Drop { name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateForeignTable {
    pub name: String,
    pub server_name: String,
    pub columns: Vec<ColumnDef>,
    #[serde(default)]
    pub checks: Vec<TableCheck>,
    /// Written NOT NULL declarations, including column clauses, retained until CHECK analysis succeeds. Older lowered definitions already encode these constraints in their columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_null_declarations: Option<Vec<NotNullDeclaration>>,
    pub options: Vec<(String, String)>,
    pub if_not_exists: bool,
}

/// A syntactically valid `CREATE FOREIGN TABLE` whose definition is analyzed after its creation namespace, skipping an existing target only when requested.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredCreateForeignTable {
    pub name: String,
    pub server_name: String,
    pub definition_sql: String,
    /// Older deferred definitions always came from `IF NOT EXISTS`.
    #[serde(default = "default_true")]
    pub if_not_exists: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransactionIsolationLevel {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

impl TransactionIsolationLevel {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadUncommitted => "read uncommitted",
            Self::ReadCommitted => "read committed",
            Self::RepeatableRead => "repeatable read",
            Self::Serializable => "serializable",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionCharacteristics {
    pub isolation: Option<TransactionIsolationLevel>,
    pub read_only: Option<bool>,
    pub deferrable: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransactionStmt {
    Begin,
    BeginWithCharacteristics(TransactionCharacteristics),
    Commit,
    CommitAndChain,
    Rollback,
    RollbackAndChain,
    SetCharacteristics(TransactionCharacteristics),
    SetSessionCharacteristics(TransactionCharacteristics),
    SetSnapshot(String),
    Savepoint(String),
    ReleaseSavepoint(String),
    RollbackToSavepoint(String),
    Prepare(String),
    CommitPrepared(String),
    RollbackPrepared(String),
}

impl TransactionStmt {
    /// Ends an explicit or implicit transaction segment without opening the next one.
    #[must_use]
    pub const fn ends_segment(&self) -> bool {
        matches!(self, Self::Commit | Self::Rollback | Self::Prepare(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorDirection {
    Forward,
    Backward,
    Absolute,
    Relative,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeclareCursorStmt {
    pub name: String,
    pub binary: bool,
    /// `None` lets the query determine scrollability, while `Some(true)` and `Some(false)` represent explicit `SCROLL` and `NO SCROLL`.
    pub scroll: Option<bool>,
    pub hold: bool,
    pub query: Box<SelectStmt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchCursorStmt {
    pub name: String,
    pub direction: CursorDirection,
    /// `PostgreSQL` uses `i64::MAX` for `ALL`; negative counts reverse `FORWARD` and `BACKWARD`.
    pub count: i64,
    pub move_only: bool,
}

#[cfg(test)]
mod tests;
