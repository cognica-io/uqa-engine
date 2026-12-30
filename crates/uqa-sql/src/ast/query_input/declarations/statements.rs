//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::special::read_explain;
use super::{invalid, Input, InputError, JSONToken, Native, Parts, Stored, Values};
use crate::ast::stored_input::{boolean, optional};
use crate::ast::{
    AlterForeignServer, ClusterStmt, CreateForeignServer, CreateForeignTable, CreateIndex,
    CursorDirection, DeclareCursorStmt, DeferredCreateForeignTable, DiscardTarget, DropKind,
    DropStmt, FetchCursorStmt, ForeignOptionChange, ForeignServerVersion, GeneratedColumn,
    GeneratedColumnKind, IndexBuildMode, IndexColumnOrder, IndexOrderingClause, ReindexStmt,
    ReindexTarget, SetConstraintName, Statement, TransactionCharacteristics,
    TransactionIsolationLevel, TransactionStmt, TruncateTarget, UserMappingAction, UserMappingStmt,
    VacuumOption, VacuumOptionValue, VacuumStmt, VacuumTarget,
};
use uqa_core::memory::Produced;

stored_struct!(UserMappingStmt {
    role: required,
    server: required,
    action: required,
});
stored_enum!(UserMappingAction {
    Create { options: required, if_not_exists: required, },
    Alter { options: required, },
    Drop { if_exists: required, },
});

stored_struct!(AlterForeignServer {
    name: required,
    version: required,
    options: required,
    new_owner: defaulted,
});
stored_enum!(ForeignServerVersion { Unchanged, Set (value), Clear, });
stored_enum!(ForeignOptionChange {
    Add { name: required, value: required, },
    Set { name: required, value: required, },
    Drop { name: required, },
});

stored_struct!(CreateForeignServer {
    name: required,
    fdw_type: required,
    server_type: defaulted,
    version: defaulted,
    options: required,
    if_not_exists: required,
});

stored_struct!(CreateForeignTable {
    name: required,
    server_name: required,
    columns: required,
    checks: defaulted,
    not_null_declarations: defaulted,
    options: required,
    if_not_exists: required,
});

stored_enum!(IndexBuildMode {
    Ordinary,
    Concurrent
});

stored_struct!(CreateIndex {
    mode: defaulted,
    included_columns: defaulted,
    column_order: defaulted,
    predicate: defaulted,
    name: optional,
    table: required,
    access_method: required,
    columns: required,
    unique: defaulted,
    nulls_not_distinct: defaulted,
    if_not_exists: required,
    options: required,
    option_namespaces: defaulted,
    key_collations: defaulted,
    key_operator_classes: defaulted,
    attribute_names: defaulted,
});

stored_enum!(CursorDirection {
    Forward,
    Backward,
    Absolute,
    Relative,
});

stored_struct!(DeclareCursorStmt {
    name: required,
    binary: required,
    scroll: optional,
    hold: required,
    query: required,
});

stored_struct!(DeferredCreateForeignTable {
    name: required,
    server_name: required,
    definition_sql: required,
    if_not_exists: default(true),
});

stored_enum!(DiscardTarget {
    All,
    Plans,
    Sequences,
    Temp,
});

stored_enum!(DropKind {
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
    ForeignServer,
});

stored_struct!(DropStmt {
    kind: required,
    names: required,
    if_exists: required,
    cascade: required,
});

stored_struct!(FetchCursorStmt {
    name: required,
    direction: required,
    count: required,
    move_only: required,
});

stored_struct!(GeneratedColumn {
    kind: required,
    expression: required,
    function_dependencies: defaulted,
});

stored_enum!(GeneratedColumnKind { Virtual, Stored });
stored_enum!(IndexOrderingClause { Direction, Nulls });

impl<'a> Input<'a, '_> {
    /// Stored index definitions and CREATE INDEX share the two required sort flags. Older positional records end before the optional collation fields.
    pub(crate) fn index_column_order(
        &mut self,
        token: JSONToken<'a>,
    ) -> Result<Produced<IndexColumnOrder>, InputError> {
        let mut value = IndexColumnOrder::default();
        self.fields_with_defaults(
            token,
            &[
                "descending",
                "nulls_first",
                "collation_oid",
                "overrides_collation",
                "operator_class_oid",
                "ordering_clause",
            ],
            0b0011,
            0b0011,
            |input, index, token| {
                match index {
                    0 => value.descending = boolean(token)?,
                    1 => value.nulls_first = boolean(token)?,
                    2 => value.collation_oid = optional(token)?,
                    3 => value.overrides_collation = boolean(token)?,
                    4 => value.operator_class_oid = optional(token)?,
                    _ => {
                        value.ordering_clause =
                            if token == JSONToken::Null {
                                None
                            } else {
                                Some(input.unit_tag_with(token, |tag| {
                                    crate::ast::stored_input::unit(&tag)
                                })?)
                            };
                    }
                }
                Ok(())
            },
        )?;
        self.scalar(value)
    }
}

impl Stored for IndexColumnOrder {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        _: &Values<'_>,
    ) -> Result<Native<Self>, InputError> {
        Native::new(input.index_column_order(token)?, input.control)
    }
}

projected_struct!(IndexColumnOrder {
    descending: required,
    nulls_first: required,
    collation_oid: defaulted,
    overrides_collation: defaulted,
    operator_class_oid: defaulted,
    ordering_clause: defaulted,
});

stored_struct!(SetConstraintName {
    catalog: optional,
    schema: optional,
    name: required,
});

stored_enum!(Statement {
    CreateDomain (value),
    AlterDomain (value),
    CreateShellType (value),
    CommentType (value),
    CreateEnum (value),
    CreateBaseType (value),
    CreateRange (value),
    CreateCompositeType (value),
    AlterEnum (value),
    AlterTypeObject (value),
    GrantType (value),
    CreateTable (value),
    CreateTableIfNotExists (value),
    CreateIndex (value),
    RenameIndex (value),
    Insert (value),
    Select (value),
    Update (value),
    Delete (value),
    Drop (value),
    AlterTable (value),
    AlterForeignTable (value),
    AlterView (value),
    CreateView {
        name: required,
        column_names: defaulted,
        body: required,
        or_replace: required,
        persistence: defaulted,
        options: defaulted,
    },
    CreateMaterializedView {
        name: required,
        placement: defaulted,
        column_names: defaulted,
        if_not_exists: defaulted,
        with_no_data: defaulted,
        options: defaulted,
        body: required,
    },
    RefreshMaterializedView {
        name: required,
        concurrently: required,
        with_no_data: required,
    },
    CreateSchema {
        name: optional,
        if_not_exists: required,
        authorization: defaulted,
    },
    AlterSchemaOwner {
        name: required,
        new_owner: required,
    },
    RenameSchema {
        name: required,
        new_name: required,
    },
    Notify {
        channel: required,
        payload: required,
    },
    Listen {
        channel: required,
    },
    Unlisten {
        channel: optional,
    },
    SetVariable {
        name: required,
        value: required,
        local: defaulted,
        is_default: defaulted,
    },
    ResetVariable {
        name: required,
    },
    ResetAllVariables,
    SetConstraints {
        constraints: required,
        deferred: required,
    },
    ShowVariable {
        name: required,
    },
    Discard {
        target: required,
    },
    Load {
        library: required,
    },
    Explain => read_explain,
    Analyze {
        table: optional,
    },
    AnalyzeTargets (value),
    AnalyzeWithOptions { targets: required, skip_locked: required },
    Vacuum (value),
    Cluster (value),
    Reindex (value),
    LockTable (value),
    Truncate {
        tables: required,
        cascade: required,
        restart_identity: defaulted,
    },
    Transaction (value),
    DeclareCursor (value),
    FetchCursor (value),
    CloseCursor {
        name: optional,
    },
    CreateSequence (value),
    AlterSequence (value),
    CreateTableAs {
        name: required,
        placement: defaulted,
        if_not_exists: required,
        column_names: defaulted,
        with_no_data: defaulted,
        select_into: defaulted,
        persistence: defaulted,
        on_commit: defaulted,
        body: required,
    },
    Prepare {
        name: required,
        parameter_types: defaulted,
        body: required,
    },
    Execute {
        name: required,
        params: required,
    },
    Deallocate {
        name: optional,
    },
    Values {
        rows: required,
    },
    CreateForeignWrapper (value),
    CreateForeignServer (value),
    AlterForeignServer (value),
    UserMapping (value),
    GrantForeignUsage (value),
    CreateForeignTable (value),
    CreateForeignTableDefinition ["CreateForeignTableIfNotExists"] (value),
    Merge (value),
    CreateFunction (value),
    DropFunction (value),
    AlterRoutine (value),
    AlterRoutineOwner (value),
    RenameRoutine (value),
    GrantRoutine (value),
    GrantTable (value),
    GrantSequence (value),
    GrantDatabase (value),
    GrantSchema (value),
    GrantRole (value),
    CreateRole (value),
    AlterRole (value),
    AlterRoleSetting (value),
    RenameRole (value),
    DropRole (value),
    AlterDefaultPrivileges (value),
    DropOwned (value),
    CreateTrigger (value),
    DropTrigger (value),
    CreateRule (value),
    RowPolicy (value),
    DropRule (value),
    DoBlock {
        language: required,
        body: required,
    },
    Call {
        name: required,
        args: required,
    },
    Empty,
    CreateCast (value),
    IndexSupport (value),
    CreateOperator (value),
    CreateTransform (value),
    TextSearch (value),
    Collation (value),
    EventTrigger (value),
    DropCast (value),
    AlterOperator (value),
    DropOperator (value),
    DropTransform (value),
    SecurityLabel (value),
    CommentObject (value),
    ReassignOwned (value),
    Statistics (value),
    Extension (value),
    Publication (value),
    Subscription (value),
});

stored_struct!(TransactionCharacteristics {
    isolation: optional,
    read_only: optional,
    deferrable: optional,
});

stored_enum!(TransactionIsolationLevel {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Serializable,
});

stored_enum!(TransactionStmt {
    Begin,
    BeginWithCharacteristics (value),
    Commit,
    CommitAndChain,
    Rollback,
    RollbackAndChain,
    SetCharacteristics (value),
    SetSessionCharacteristics (value),
    SetSnapshot (value),
    Savepoint (value),
    ReleaseSavepoint (value),
    RollbackToSavepoint (value),
    Prepare (value),
    CommitPrepared (value),
    RollbackPrepared (value),
});

stored_struct!(TruncateTarget {
    table: required,
    include_descendants: default(true),
});

stored_struct!(VacuumOption {
    name: required,
    value: optional,
});

stored_enum!(VacuumOptionValue {
    Boolean (value),
    Integer (value),
    String (value),
});

stored_enum!(ReindexTarget {
    Index (value),
    Table (value),
    Schema (value),
    Database { name: optional, },
    System { name: optional, },
});

stored_struct!(ReindexStmt {
    target: required,
    mode: required,
    verbose: required,
    tablespace: optional,
});

stored_struct!(ClusterStmt {
    relation: optional,
    index: optional,
    verbose: required,
});

stored_struct!(VacuumStmt {
    options: defaulted,
    targets: defaulted,
});

stored_struct!(VacuumTarget {
    catalog: optional,
    table: required,
    include_descendants: default(true),
    columns: defaulted,
});
