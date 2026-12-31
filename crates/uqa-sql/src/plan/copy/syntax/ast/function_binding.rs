//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_enum!(crate::ast::BooleanTest {
    IsTrue,
    IsNotTrue,
    IsFalse,
    IsNotFalse,
    IsUnknown,
    IsNotUnknown
});

impl SyntaxCopy for crate::catalog::extensions::ModelChoice {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        copying.check()?;
        Ok(self.clone())
    }
}

syntax_struct!(crate::catalog::extensions::ModelScanBinding { target, access });

syntax_struct!(crate::catalog::extensions::BoundModelScan {
    oid,
    object_id,
    schema_generation,
    operation
});

syntax_struct!(crate::ast::CompositeFieldBinding {
    type_oid,
    number,
    result_type,
    collation_oid,
    dropped,
    changed_type
});

syntax_enum!(crate::ir::BoundSubqueryTest {
    Comparison { strategy, operators },
    Function { operator, binding }
});

syntax_struct!(crate::ast::FunctionBinding {
    object_id,
    builtin_oid,
    name,
    argument_types,
    builtin,
    dispatch,
    invocation,
    value_binding,
    resolution_error,
    input_collation
});

impl SyntaxCopy for crate::ast::TypeSupportOperation {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        copying.check()?;
        Ok(*self)
    }
}

syntax_struct!(crate::catalog::casts::CastKey { source, target });

syntax_enum!(crate::ast::FunctionDispatch {
    BinaryCast(value0),
    InputOutputCast(value0),
    NumericOperator(value0),
    CatalogBinary,
    TypeSupport { operation, type_oid },
    ObjectPrivilege(value0),
    CatalogRecord(value0),
    ModelReport(value0),
    Backend(value0),
    IndexBuildPhaseName,
    OperatorProcedure(value0),
    TextOutput(value0),
    Pattern { operator, oid },
    PatternEscape { similar },
    BooleanTest(value0),
    Collate { oid },
    CollationFor { collation_oid, noncollatable_type_oid },
    TypeOf { type_oid },
    NamedArgument,
    VariadicArgument,
    ArraySubscripts,
    ArraySlices,
    ArraySlicesWithBounds(value0),
    Subscript,
    Slice,
    FieldSelect,
    AssignmentStore,
    AnyOperator,
    AllOperator,
    IsDistinct,
    DistinctNot,
    RowDistinct,
    ValueIsDistinct,
    ValueNullTest { negated },
    XMLParse {document, preserve_whitespace},
    BetweenSymmetric,
    ToBinInt4,
    ToBinInt8,
    ToHexInt4,
    ToHexInt8,
    ToOctInt4,
    ToOctInt8,
    RandomInt4Range,
    RandomInt8Range,
    RandomNumericRange,
    RegexSubstring,
    SimilarSubstring,
    ArraySortJSON,
    Concat { oid },
    ArrayConcat,
    ArrayAppend,
    ArrayPrepend,
    JSONExtractPath { as_text, jsonb },
    JSONExtract { as_text, path },
    Range { operation, subtype, multirange },
    DeclaredRange { operation, type_oid },
    Enum { operation, type_oid },
    MergeAction,
    Conditional(value0)
});

syntax_enum!(
    crate::catalog::security::privilege_inquiries::ObjectPrivilegeFunction {
        LargeObject,
        Parameter
    }
);

syntax_enum!(crate::catalog::builtin_routines::TextOutputFunction {
    Concat,
    ConcatWithSeparator,
    Format
});

syntax_enum!(crate::catalog::extensions::ModelReport {
    Instances,
    Operations,
    Statistics
});

syntax_enum!(crate::catalog::record_function::CatalogRecord {
    Locks,
    WaitEvents,
    MultiXactMembers,
    MCVListItems,
    Activity,
    SharedMemoryAllocations,
    SharedMemoryAllocationsNUMA,
    BackendMemoryContexts,
    ActiveIO,
    Progress,
    Config,
    FileSettings,
    HBAFileRules,
    IdentFileMappings,
    SLRU,
    RecoveryPrefetch,
    Archiver,
    IO,
    WAL,
    BackendIO,
    BackendWAL,
    AvailableExtensions,
    AvailableExtensionVersions,
    ExtensionUpdatePaths,
    PublicationTables,
    ReplicationOriginStatus,
    SubscriptionWorkers,
    SubscriptionStats,
    ReplicationSlots,
    ReplicationSlotStats,
    CreatePhysicalSlot,
    CreateLogicalSlot,
    AdvanceSlot,
    CopyPhysicalSlot,
    CopyPhysicalSlotTemporary,
    CopyLogicalSlot,
    CopyLogicalSlotTemporary,
    CopyLogicalSlotPlugin,
    WALSenders,
    WALReceiver,
    PreparedTransactions,
    ParserTokensByName,
    ParserTokensByOID,
    IdentifyObject,
    IdentifyObjectAsAddress,
    GetObjectAddress
});

macro_rules! backend_operations {
    ($($operation:ident => $signature:expr,)*) => {
        syntax_enum!(crate::catalog::builtin_routines::BackendFunction { $($operation),* });
    };
}
crate::catalog::builtin_routines::backend_routines!(backend_operations);

syntax_enum!(crate::ast::ConditionalExpression {
    Coalesce,
    Greatest,
    Least,
    NullIf
});

syntax_enum!(crate::ast::FunctionResolutionError {
    UndefinedFunction { signature },
    Operator(value0)
});

syntax_enum!(crate::ast::SQLValueExpression {
    CurrentDate,
    CurrentTime(value0),
    CurrentTimestamp(value0),
    LocalTime(value0),
    LocalTimestamp(value0),
    CurrentRole,
    CurrentUser,
    User,
    SessionUser,
    CurrentCatalog,
    CurrentSchema
});

syntax_struct!(crate::ast::ArrayOperator { oid, left, right });

syntax_enum!(crate::ast::FunctionValueBinding {
    ArrayOperator(value0),
    CompositeField(value0),
    Assignment(value0),
    OutputTypes(value0),
    Operator(value0),
    OperatorSyntax(value0),
    ModelScan(value0),
    OperatorNamespace(value0),
    SQLValue(value0),
    CompositeElement(value0)
});

syntax_enum!(crate::catalog::operators::ScalarOperator {
    Overlap,
    Contains,
    ContainedBy,
    Match,
    PathExists,
    Adjacent,
    DeletePath,
    HasKey,
    HasAnyKey,
    HasAllKeys
});
syntax_enum!(crate::ast::NumericOperator {
    Modulo,
    Power,
    Plus,
    SquareRoot,
    CubeRoot,
    Absolute,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    ShiftLeft,
    ShiftRight
});

syntax_struct!(crate::ast::OperatorResolutionError { sqlstate, message });

syntax_enum!(crate::ast::RangeFunctionOperation {
    Lower,
    Upper,
    IsEmpty,
    LowerInclusive,
    UpperInclusive,
    LowerInfinite,
    UpperInfinite,
    Merge,
    Multirange,
    Overlap,
    Contains,
    ContainedBy,
    ContainsElement,
    ElementContainedBy,
    Adjacent,
    StrictlyLeft,
    StrictlyRight,
    DoesNotExtendRight,
    DoesNotExtendLeft
});

syntax_struct!(crate::ast::RoutineInvocationBinding {
    argument_positions,
    argument_targets,
    argument_sources,
    parameter_types,
    return_type,
    variadic_mode
});

syntax_enum!(crate::ast::RoutineVariadicMode {
    None,
    Expanded { parameter_index },
    Explicit { parameter_index }
});
