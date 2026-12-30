//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(observe crate::ast::UserMappingStmt {
    role,
    server,
    action
});
syntax_enum!(observe crate::ast::UserMappingAction {
    Create { options, if_not_exists },
    Alter { options },
    Drop { if_exists }
});

syntax_struct!(observe crate::ast::AlterForeignServer {
    name,
    version,
    options,
    new_owner
});
syntax_enum!(observe crate::ast::ForeignServerVersion { Unchanged, Set(value0), Clear });
syntax_enum!(observe crate::ast::ForeignOptionChange {
    Add { name, value },
    Set { name, value },
    Drop { name }
});

syntax_struct!(observe crate::ast::CreateForeignServer {
    name,
    fdw_type,
    server_type,
    version,
    options,
    if_not_exists
});

syntax_struct!(observe crate::ast::CreateForeignTable {
    name,
    server_name,
    columns,
    checks,
    not_null_declarations,
    options,
    if_not_exists
});

syntax_enum!(observe crate::ast::IndexBuildMode { Ordinary, Concurrent });
syntax_struct!(observe crate::ast::CreateIndex {
    mode,
    included_columns,
    column_order,
    predicate,
    name,
    table,
    access_method,
    columns,
    unique,
    nulls_not_distinct,
    if_not_exists,
    options,
    option_namespaces,
    key_collations,
    key_operator_classes,
    attribute_names,
});

syntax_enum!(observe crate::ast::CursorDirection {
    Forward,
    Backward,
    Absolute,
    Relative
});

syntax_struct!(observe crate::ast::DeclareCursorStmt {
    name,
    binary,
    scroll,
    hold,
    query
});

syntax_struct!(observe crate::ast::DeferredCreateForeignTable {
    name,
    server_name,
    definition_sql,
    if_not_exists
});

native_struct!(observe crate::ast::DeleteStmt {
    table,
    target_relation_bound,
    target_qualifier,
    target_alias,
    include_descendants,
    r#where,
    with,
    using,
    returning,
    returning_aliases
});

syntax_enum!(observe crate::ast::DiscardTarget {
    All,
    Plans,
    Sequences,
    Temp
});

syntax_enum!(observe crate::ast::DropKind {
    ForeignWrapper,
    Table,
    ForeignTable,
    Index,
    View,
    MaterializedView,
    Schema,
    Sequence,
    Domain,
    Type,
    ForeignServer
});

syntax_struct!(observe crate::ast::DropStmt {
    kind,
    names,
    if_exists,
    cascade
});

syntax_struct!(observe crate::ast::FetchCursorStmt {
    name,
    direction,
    count,
    move_only
});

syntax_struct!(observe crate::ast::GeneratedColumn {
    kind,
    expression,
    function_dependencies
});

syntax_enum!(observe crate::ast::GeneratedColumnKind { Virtual, Stored });

syntax_enum!(observe crate::ast::IndexOrderingClause { Direction, Nulls });

syntax_struct!(observe crate::ast::IndexColumnOrder {
    ordering_clause,
    descending,
    nulls_first,
    collation_oid,
    overrides_collation,
    operator_class_oid,
});

native_struct!(observe crate::ast::InsertStmt {
    table,
    target_relation_bound,
    target_qualifier,
    target_alias,
    include_descendants,
    columns,
    overriding,
    with,
    rows,
    select_source,
    on_conflict,
    returning,
    returning_aliases
});

native_struct!(observe inline, crate::ast::MergeStmt {
    with,
    target,
    target_qualifier,
    target_alias,
    target_column_bindings,
    include_descendants,
    source,
    join_condition,
    when_clauses,
    returning,
    returning_aliases
} observe observe_merge);

impl SyntaxCopy for crate::ast::MergeTargetColumnBinding {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        copying.check()?;
        copying.has_merge_targets = true;
        if copying.purpose == crate::plan::copy::CopyPurpose::Stored {
            return crate::plan::copy::stored_plan::Inline::project(self, copying);
        }
        Ok(Self {
            object_id: copying.field("object_id", |_| Ok(self.object_id))?,
            attribute_number: copying.field("attribute_number", |_| Ok(self.attribute_number))?,
            domain_dependencies: copying.field("domain_dependencies", |copying| {
                self.domain_dependencies.copy_syntax(copying)
            })?,
        })
    }
}

uqa_sql_types::observe_syntax!(struct crate::ast::MergeTargetColumnBinding {object_id, attribute_number, domain_dependencies});

native_enum!(observe crate::ast::MergeWhen {
    UpdateMatched { condition, assignments },
    DeleteMatched { condition },
    UpdateNotMatchedBySource { condition, assignments },
    DeleteNotMatchedBySource { condition },
    InsertNotMatched { condition, columns, overriding, values },
    NothingMatched { condition },
    NothingNotMatched { condition },
    NothingNotMatchedBySource { condition }
});

native_enum!(crate::ast::ConflictTargetConstraint { Unqualified, Named(value0), Collations(value0),Qualified{collations,classes} });
native_struct!(observe crate::ast::OnConflict {
    predicate,
    constraint,
    conflict_columns,
    expressions,
    action
});

native_enum!(observe crate::ast::OnConflictAction {
    Nothing,
    Update { assignments, r#where }
});

syntax_struct!(crate::ast::ReturningAliases {
    old,
    new,
    old_explicit,
    new_explicit
});

native_struct!(
    observe recursive,
    crate::ast::SelectStmt {
        windows,
        projections,
        values,
        from,
        r#where,
        group_by,
        grouping_sets,
        group_distinct,
        having,
        order_by,
        limit,
        with_ties,
        offset,
        with,
        set_op,
        distinct,
        distinct_on,
        locking
    }
);

syntax_struct!(observe crate::ast::SetConstraintName {
    catalog,
    schema,
    name
});

native_struct!(observe crate::ast::SetOp {
    kind,
    all,
    left,
    right,
    combined_order_by,
    combined_limit,
    combined_with_ties,
    combined_offset
});

syntax_enum!(observe crate::ast::SetOpKind {
    Union,
    Intersect,
    Except
});

syntax_enum!(observe crate::ast::Statement {
    CreateDomain(value0),
    AlterDomain(value0),
    CreateShellType(value0),
    CommentType(value0),
    CreateEnum(value0),
    CreateBaseType(value0),
    CreateRange(value0),
    CreateCompositeType(value0),
    AlterEnum(value0),
    AlterTypeObject(value0),
    GrantType(value0),
    CreateTable(value0),
    CreateTableIfNotExists(value0),
    CreateIndex(value0),
    RenameIndex(value0),
    Insert(value0),
    Select(value0),
    Update(value0),
    Delete(value0),
    Drop(value0),
    AlterTable(value0),
    AlterForeignTable(value0),
    AlterView(value0),
    CreateView { name, column_names, body, or_replace, persistence, options },
    CreateMaterializedView { name, placement, column_names, if_not_exists, with_no_data, options, body },
    RefreshMaterializedView { name, concurrently, with_no_data },
    CreateSchema { name, if_not_exists, authorization },
    AlterSchemaOwner { name, new_owner },
    RenameSchema { name, new_name },
    Notify { channel, payload },
    Listen { channel },
    Unlisten { channel },
    SetVariable { name, value, local, is_default },
    ResetVariable { name },
    ResetAllVariables,
    SetConstraints { constraints, deferred },
    ShowVariable { name },
    Discard { target },
    Load { library },
    Explain { options, body },
    Analyze { table },
    AnalyzeTargets(value0),
    AnalyzeWithOptions { targets, skip_locked },
    Vacuum(value0),
    Cluster(value0),
    Reindex(value0),
    LockTable(value0),
    Truncate { tables, cascade, restart_identity },
    Transaction(value0),
    DeclareCursor(value0),
    FetchCursor(value0),
    CloseCursor { name },
    CreateSequence(value0),
    AlterSequence(value0),
    CreateTableAs { name, placement, if_not_exists, column_names, with_no_data, select_into, persistence, on_commit, body },
    Prepare { name, parameter_types, body },
    Execute { name, params },
    Deallocate { name },
    Values { rows },
    CreateForeignWrapper(value0),
    CreateForeignServer(value0),
    AlterForeignServer(value0),
    UserMapping(value0),
    GrantForeignUsage(value0),
    CreateForeignTable(value0),
    CreateForeignTableDefinition(value0),
    Merge(value0),
    CreateFunction(value0),
    DropFunction(value0),
    AlterRoutine(value0),
    AlterRoutineOwner(value0),
    RenameRoutine(value0),
    GrantRoutine(value0),
    GrantTable(value0),
    GrantSequence(value0),
    GrantDatabase(value0),
    GrantSchema(value0),
    GrantRole(value0),
    CreateRole(value0),
    AlterRole(value0),
    AlterRoleSetting(value0),
    RenameRole(value0),
    DropRole(value0),
    AlterDefaultPrivileges(value0),
    DropOwned(value0),
    CreateTrigger(value0),
    DropTrigger(value0),
    CreateRule(value0),
    RowPolicy(value0),
    DropRule(value0),
    DoBlock { language, body },
    Call { name, args },
    Empty,
    CreateCast(value0),
    IndexSupport(value0),
    CreateOperator(value0),
    CreateTransform(value0),
    TextSearch(value0),
    Collation(value0),
    Statistics(value0),
    Extension(value0),
    Publication(value0),
    Subscription(value0),
    EventTrigger(value0),
    DropCast(value0),
    AlterOperator(value0),
    DropOperator(value0),
    DropTransform(value0),
    SecurityLabel(value0),
    CommentObject(value0),
    ReassignOwned(value0)
});

syntax_struct!(observe crate::ast::TransactionCharacteristics {
    isolation,
    read_only,
    deferrable
});

syntax_enum!(observe crate::ast::TransactionIsolationLevel {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Serializable
});

syntax_enum!(observe crate::ast::TransactionStmt {
    Begin,
    BeginWithCharacteristics(value0),
    Commit,
    CommitAndChain,
    Rollback,
    RollbackAndChain,
    SetCharacteristics(value0),
    SetSessionCharacteristics(value0),
    SetSnapshot(value0),
    Savepoint(value0),
    ReleaseSavepoint(value0),
    RollbackToSavepoint(value0),
    Prepare(value0),
    CommitPrepared(value0),
    RollbackPrepared(value0)
});

syntax_struct!(observe crate::ast::TruncateTarget {
    table,
    include_descendants
});

native_struct!(observe crate::ast::UpdateStmt {
    table,
    target_relation_bound,
    target_qualifier,
    target_alias,
    include_descendants,
    assignments,
    r#where,
    with,
    from,
    returning,
    returning_aliases
});

syntax_struct!(observe crate::ast::VacuumOption { name, value });

syntax_enum!(observe crate::ast::VacuumOptionValue {
    Boolean(value0),
    Integer(value0),
    String(value0)
});

syntax_struct!(observe crate::ast::ClusterStmt { relation, index, verbose });
syntax_enum!(observe crate::ast::ReindexTarget {
    Index(value0),
    Table(value0),
    Schema(value0),
    Database { name },
    System { name }
});
syntax_struct!(observe crate::ast::ReindexStmt { target, mode, verbose, tablespace });
syntax_struct!(observe crate::ast::VacuumStmt { options, targets });

syntax_struct!(observe crate::ast::VacuumTarget {
    catalog,
    table,
    include_descendants,
    columns
});
