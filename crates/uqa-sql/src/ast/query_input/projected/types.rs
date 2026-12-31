//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::ast::{
    ColumnType, CompositeRowBinding, CompositeRowLayout, CompositeTypeReference, EnumTypeReference,
    IntervalFields, RangeAlignment, RangeSubtype, RangeTypeReference, ShellTypeReference,
};

projected_enum!(ColumnType {
    Named(value),
    SmallInteger,
    Integer,
    BigInteger,
    Oid,
    Xid,
    CommandId,
    TupleIdentifier,
    LogSequenceNumber,
    Boolean,
    Void,
    Text,
    RefCursor,
    Name,
    Uuid,
    Varchar(value),
    Bpchar,
    Character(value),
    Real,
    DoublePrecision,
    Numeric { precision: optional, scale: optional },
    JSON as "Json",
    XML as "Xml",
    JSONB as "JsonB",
    Bytea,
    Bit(value),
    VarBit(value),
    InternalChar,
    Regproc,
    Regprocedure,
    Regoper,
    Regoperator,
    Regclass,
    Regnamespace,
    Regcollation,
    Regconfig,
    Regdictionary,
    Regrole,
    Regtype,
    PgNodeTree,
    Statistics(value),
    TSVector as "TsVector",
    TSQuery,
    ACLItem,
    Int2Vector,
    OidVector,
    AnyArray,
    Pseudo(value),
    Record,
    Array(value),
    Date,
    Time,
    TimePrecision(value),
    TimeTz,
    TimeTzPrecision(value),
    Timestamp,
    TimestampPrecision(value),
    TimestampTz,
    TimestampTzPrecision(value),
    Interval,
    IntervalWithFields { fields: required, precision: optional },
    Range(value),
    Multirange(value),
    DeclaredRange(value),
    DeclaredMultirange(value),
    Vector(value),
    Tensor(value),
    Domain { schema: required, name: required, oid: required, array_oid: defaulted, collation_oid: defaulted, base: required },
    Shell(value),
    Base(value),
    Enum(value),
    Composite(value),
    Inet,
    Point,
    JSONPath
});

use crate::ast::ExpressionPseudoType;
projected_enum!(ExpressionPseudoType {
    Unknown,
    CString,
    Any,
    AnyElement,
    AnyNonArray,
    AnyEnum,
    AnyRange,
    AnyMultiRange,
    AnyCompatibleMultiRange,
    AnyCompatible,
    AnyCompatibleArray,
    AnyCompatibleNonArray,
    AnyCompatibleRange,
    Trigger,
    EventTrigger
});

projected_enum!(RangeSubtype {
    Integer,
    BigInteger,
    Numeric,
    Date,
    Timestamp,
    TimestampTz
});

projected_enum!(RangeAlignment { Integer, Double });

projected_struct!(RangeTypeReference {
    schema: required,
    name: required,
    oid: required,
    array_oid: required,
    alignment: required
});

use crate::{ast::BaseTypeReference, catalog::base_type::TypeFields};

projected_struct!(BaseTypeReference {
    schema: required,
    name: required,
    oid: required,
    object_id: required,
    metadata: required
});

projected_struct!(TypeFields {
    attributes: required,
    oids: required,
    input: required,
    output: required,
    receive: required,
    send: required
});

projected_struct!(ShellTypeReference {
    schema: required,
    name: required,
    oid: required,
    object_id: required
});

projected_struct!(EnumTypeReference {
    schema: required,
    name: required,
    oid: required,
    array_oid: required
});

projected_struct!(CompositeTypeReference {
    schema: required,
    name: required,
    oid: required,
    array_oid: required,
    relation_oid: required
});

projected_struct!(CompositeRowBinding {
    ty: required,
    attributes: required,
    layout: defaulted,
    argument_types: defaulted
} unknown(deny_unknown));

projected_struct!(CompositeRowLayout {
    width: required,
    implicit: required
} unknown(deny_unknown));

projected_enum!(IntervalFields {
    All,
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
    YearToMonth,
    DayToHour,
    DayToMinute,
    DayToSecond,
    HourToMinute,
    HourToSecond,
    MinuteToSecond
});
