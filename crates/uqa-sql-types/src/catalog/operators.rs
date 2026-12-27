//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

macro_rules! operand_types {
    ($($variant:ident = $oid:literal => $name:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u32)]
        pub enum OperandType { $($variant = $oid),* }

        impl OperandType {
            pub const fn catalog_name(self) -> &'static str {
                match self { $(Self::$variant => $name),* }
            }

            pub const fn from_oid(oid: u32) -> Option<Self> {
                match oid { $($oid => Some(Self::$variant),)* _ => None }
            }
        }
    };
}

// PostgreSQL typnames preserve distinctions such as "name" versus "text" during overload selection.
operand_types! {
    Absent = 0 => "",
    Bool = 16 => "bool",
    Bytea = 17 => "bytea",
    Char = 18 => "char",
    Name = 19 => "name",
    Int8 = 20 => "int8",
    Int2 = 21 => "int2",
    Int4 = 23 => "int4",
    Text = 25 => "text",
    Oid = 26 => "oid",
    Tid = 27 => "tid",
    Xid = 28 => "xid",
    Cid = 29 => "cid",
    OidVector = 30 => "oidvector",
    JSON = 114 => "json",
    Point = 600 => "point",
    Lseg = 601 => "lseg",
    Path = 602 => "path",
    Box = 603 => "box",
    Polygon = 604 => "polygon",
    Line = 628 => "line",
    Cidr = 650 => "cidr",
    Float4 = 700 => "float4",
    Float8 = 701 => "float8",
    Circle = 718 => "circle",
    MacAddr8 = 774 => "macaddr8",
    Money = 790 => "money",
    MacAddr = 829 => "macaddr",
    Inet = 869 => "inet",
    BoolArray = 1000 => "_bool",
    TextArray = 1009 => "_text",
    ACLItem = 1033 => "aclitem",
    ACLItemArray = 1034 => "_aclitem",
    BpChar = 1042 => "bpchar",
    Date = 1082 => "date",
    Time = 1083 => "time",
    Timestamp = 1114 => "timestamp",
    TimestampTz = 1184 => "timestamptz",
    Interval = 1186 => "interval",
    TimeTz = 1266 => "timetz",
    Bit = 1560 => "bit",
    VarBit = 1562 => "varbit",
    Numeric = 1700 => "numeric",
    Record = 2249 => "record",
    AnyArray = 2277 => "anyarray",
    AnyElement = 2283 => "anyelement",
    AnyNonArray = 2776 => "anynonarray",
    Uuid = 2950 => "uuid",
    LogSequenceNumber = 3220 => "pg_lsn",
    AnyEnum = 3500 => "anyenum",
    TsVector = 3614 => "tsvector",
    TsQuery = 3615 => "tsquery",
    GtsVector = 3642 => "gtsvector",
    JSONB = 3802 => "jsonb",
    AnyRange = 3831 => "anyrange",
    JSONPath = 4072 => "jsonpath",
    AnyMultirange = 4537 => "anymultirange",
    Xid8 = 5069 => "xid8",
    AnyCompatible = 5077 => "anycompatible",
    AnyCompatibleArray = 5078 => "anycompatiblearray",
}
