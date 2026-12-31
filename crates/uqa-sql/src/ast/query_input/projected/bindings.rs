//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::ast::{
    ArrayOperator, AssignmentBinding, AssignmentPathStep, BooleanTest, CompositeFieldBinding,
    ConditionalExpression, FunctionDispatch, FunctionResolutionError, FunctionValueBinding,
    NumericOperator, OperatorResolutionError, RangeFunctionOperation, RoutineInvocationBinding,
    RoutineVariadicMode,
};
use crate::catalog::builtin_routines::{BackendFunction, TextOutputFunction};
use crate::catalog::extensions::{BoundModelScan, ModelReport};
use crate::catalog::record_function::CatalogRecord;
use crate::catalog::security::privilege_inquiries::ObjectPrivilegeFunction;

use crate::ast::SQLValueExpression;
projected_enum!(SQLValueExpression {
    CurrentDate,
    CurrentTime(value),
    CurrentTimestamp(value),
    LocalTime(value),
    LocalTimestamp(value),
    CurrentRole,
    CurrentUser,
    User,
    SessionUser,
    CurrentCatalog,
    CurrentSchema
});

projected_struct!(ArrayOperator {
    oid: required,
    left: required,
    right: required
});

projected_enum!(FunctionValueBinding {
    ArrayOperator as "array_operator"(value),
    CompositeField as "composite_field"(value),
    Assignment as "assignment"(value),
    OutputTypes as "output_types"(value),
    Operator as "operator"(value),
    OperatorSyntax as "operator_syntax"(value),
    OperatorNamespace as "operator_namespace"(value),
    ModelScan as "model_scan"(value),
    SQLValue as "sql_value"(value),
    CompositeElement as "composite_element"(value)
});

projected_struct!(BoundModelScan {
    oid: required,
    object_id: required,
    schema_generation: required,
    operation: required
});

projected_struct!(CompositeFieldBinding {
    type_oid: required,
    number: required,
    result_type: required,
    collation_oid: defaulted,
    dropped: required,
    changed_type: defaulted
});

projected_enum!(FunctionResolutionError {
    UndefinedFunction { signature: required },
    Operator(value)
});

projected_struct!(OperatorResolutionError {
    sqlstate: required,
    message: required
});

use crate::catalog::casts::CastKey;
projected_struct!(CastKey {
    source: required,
    target: required
});

projected_enum!(FunctionDispatch {
    BinaryCast(value),
    InputOutputCast(value),
    NumericOperator(value),
    CatalogBinary,
    TypeSupport { operation: required, type_oid: required },
    ObjectPrivilege(value),
    CatalogRecord as "LockObservation"(value),
    ModelReport(value),
    Backend(value),
    IndexBuildPhaseName,
    OperatorProcedure(value),
    TextOutput(value),
    Pattern { operator: required, oid: optional },
    PatternEscape { similar: required },
    BooleanTest(value),
    Collate { oid: optional },
    CollationFor { collation_oid: required, noncollatable_type_oid: optional },
    TypeOf { type_oid: required },
    NamedArgument,
    VariadicArgument,
    ArraySubscripts,
    ArraySlices,
    ArraySlicesWithBounds(value),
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
    ValueNullTest { negated: required },
    XMLParse {document:required, preserve_whitespace:required},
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
    ArraySortJSON as "ArraySortJson",
    Concat { oid: optional },
    ArrayConcat,
    ArrayAppend,
    ArrayPrepend,
    JSONExtractPath as "JsonPath" { as_text: required, jsonb: required },
    JSONExtract as "JsonExtract" { as_text: required, path: required },
    Range { operation: required, subtype: required, multirange: required },
    DeclaredRange { operation: required, type_oid: required },
    Enum { operation: required, type_oid: required },
    MergeAction,
    Conditional(value)
});

use crate::ast::TypeSupportOperation;
projected_enum!(TypeSupportOperation {
    Input,
    Output,
    Send,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Compare,
    Smaller,
    Larger,
    Hash,
    ExtendedHash,
    FromNumeric,
    AddOffset,
    SubtractOffset,
    Difference
});

projected_enum!(TextOutputFunction {
    Concat,
    ConcatWithSeparator,
    Format
});

projected_enum!(ModelReport {
    Instances,
    Operations,
    Statistics
});

projected_enum!(CatalogRecord {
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
        projected_enum!(BackendFunction { $($operation),* });
    };
}
crate::catalog::builtin_routines::backend_routines!(backend_operations);

projected_enum!(ObjectPrivilegeFunction {
    LargeObject,
    Parameter
});

projected_enum!(ConditionalExpression {
    Coalesce,
    Greatest,
    Least,
    NullIf
});

projected_enum!(BooleanTest {
    IsTrue,
    IsNotTrue,
    IsFalse,
    IsNotFalse,
    IsUnknown,
    IsNotUnknown
});

projected_enum!(RangeFunctionOperation {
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

use crate::catalog::operators::ScalarOperator;
projected_enum!(ScalarOperator {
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
projected_enum!(NumericOperator {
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

projected_struct!(RoutineInvocationBinding {
    argument_positions: required,
    argument_targets: required,
    argument_sources: defaulted,
    parameter_types: required,
    return_type: optional,
    variadic_mode: required
});

projected_enum!(RoutineVariadicMode {
    None,
    Expanded { parameter_index: required },
    Explicit { parameter_index: required }
});

projected_struct!(AssignmentBinding {
    path: required,
    value_argument: required
});

projected_enum!(AssignmentPathStep {
    Field { type_oid: required, number: required },
    Subscripts { first_argument: required, dimensions: required, slice: required, bounds: required }
});
