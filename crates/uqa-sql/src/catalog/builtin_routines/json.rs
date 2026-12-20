//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Input, operation and OUT fields for `PostgreSQL` JSON inspection and expansion.

use super::BuiltinRoutineCatalogEntry;
use crate::{ast::FunctionBinding, catalog::operators::OperandType as Type, ColumnType};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JSONPathOperation {
    Exists,
    Match,
    Query,
    QueryArray,
    QueryFirst,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JSONRecordOperation {
    ToRecord,
    ToRecordSet,
    Populate,
    PopulateSet,
    Validate,
}

impl JSONRecordOperation {
    pub const fn has_base(self) -> bool {
        matches!(self, Self::Populate | Self::PopulateSet | Self::Validate)
    }

    pub const fn returns_set(self) -> bool {
        matches!(self, Self::ToRecordSet | Self::PopulateSet)
    }

    pub const fn returns_record(self) -> bool {
        !matches!(self, Self::Validate)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JSONOperation {
    Record(JSONRecordOperation),
    TypeOf,
    Path(JSONPathOperation),
    ArrayLength,
    Keys,
    Elements { text: bool },
    Each { text: bool },
}

#[derive(Clone, Copy, Debug)]
pub struct JSONFunction {
    pub entry: BuiltinRoutineCatalogEntry,
    pub operation: JSONOperation,
    pub(crate) operator: bool,
    pub(super) all_types: Option<&'static [i64]>,
}

macro_rules! json_routines {
    ($($id:ident => ($oid:literal, $name:literal, $input:ident, $output:ident, $operation:expr $(, $value:ident)?)),+ $(,)?) => {
        $(pub(crate) const $id: JSONFunction = JSONFunction {
            operation: $operation,
            operator: false,
            entry: BuiltinRoutineCatalogEntry {
                argument_names: match $operation {
                    JSONOperation::Each { .. } => &["from_json", "key", "value"],
                    JSONOperation::Elements { .. } => &["from_json", "value"],
                    _ => &[],
                },
                ..super::strict_scalar($oid, $name, &[Type::$input as i64], Type::$output as i64, "i", false)
            },
            all_types: json_routines!(@fields $input, $output $(, $value)?),
        };)+
        impl JSONFunction {
            const fn member_by_oid(oid: i64) -> Option<Self> {
                match oid {
                    $($oid => Some($id),)+
                    _ => None,
                }
            }

            fn member_lookup(name: &str) -> Option<Self> {
                super::lookup_catalog_name(name, |local| match local {
                    $($name => Some($id),)+
                    _ => None,
                })
            }
        }
        pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[$($id.entry),+];
    };
    (@fields $input:ident, Record, $value:ident) => {
        Some(&[Type::$input as i64, Type::Text as i64, Type::$value as i64])
    };
    (@fields $input:ident, $output:ident, $value:ident) => {
        Some(&[Type::$input as i64, Type::$value as i64])
    };
    (@fields $input:ident, $output:ident) => { None };
}

use JSONOperation::{ArrayLength, Each, Elements, Keys, TypeOf};

json_routines! {
    TYPE => (3968, "json_typeof", JSON, Text, TypeOf),
    BINARY_TYPE => (3210, "jsonb_typeof", JSONB, Text, TypeOf),
    LENGTH => (3956, "json_array_length", JSON, Int4, ArrayLength),
    BINARY_LENGTH => (3207, "jsonb_array_length", JSONB, Int4, ArrayLength),
    KEYS => (3957, "json_object_keys", JSON, Text, Keys),
    BINARY_KEYS => (3931, "jsonb_object_keys", JSONB, Text, Keys),
    ELEMENTS => (3955, "json_array_elements", JSON, JSON, Elements { text: false }, JSON),
    BINARY_ELEMENTS => (3219, "jsonb_array_elements", JSONB, JSONB, Elements { text: false }, JSONB),
    ELEMENTS_TEXT => (3969, "json_array_elements_text", JSON, Text, Elements { text: true }, Text),
    BINARY_ELEMENTS_TEXT => (3465, "jsonb_array_elements_text", JSONB, Text, Elements { text: true }, Text),
    EACH => (3958, "json_each", JSON, Record, Each { text: false }, JSON),
    BINARY_EACH => (3208, "jsonb_each", JSONB, Record, Each { text: false }, JSONB),
    EACH_TEXT => (3959, "json_each_text", JSON, Record, Each { text: true }, Text),
    BINARY_EACH_TEXT => (3932, "jsonb_each_text", JSONB, Record, Each { text: true }, Text),
}

impl JSONFunction {
    pub(crate) const fn by_oid(oid: i64) -> Option<Self> {
        match Self::member_by_oid(oid) {
            Some(function) => Some(function),
            None => match Self::path_by_oid(oid) {
                Some(function) => Some(function),
                None => Self::record_by_oid(oid),
            },
        }
    }

    pub fn lookup(name: &str) -> Option<Self> {
        Self::member_lookup(name)
            .or_else(|| Self::path_lookup(name))
            .or_else(|| Self::record_lookup(name))
    }

    pub fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        super::operation_for_call(name, binding, Self::by_oid, Self::lookup)
    }

    pub const fn record(self) -> Option<JSONRecordOperation> {
        match self.operation {
            JSONOperation::Record(op) => Some(op),
            _ => None,
        }
    }

    pub const fn returns_record(self) -> bool {
        matches!(self.record(), Some(op) if op.returns_record())
    }

    pub const fn returns_set(self) -> bool {
        if let Some(op) = self.record() {
            return op.returns_set();
        }
        matches!(
            self.operation,
            Keys | Elements { .. } | Each { .. } | JSONOperation::Path(JSONPathOperation::Query)
        )
    }

    /// FROM also accepts a single record, whose fields form the output columns.
    pub fn source(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        Self::for_call(name, binding).filter(|f| f.returns_set() || f.returns_record())
    }

    pub(crate) fn invalid_base(self) -> crate::SQLError {
        crate::SQLError::Routine {
            sqlstate: "42804".into(),
            message: format!("first argument of {} must be a row type", self.entry.name),
        }
    }

    pub(crate) fn base_argument(self, binding: &FunctionBinding) -> Option<usize> {
        if !self.record()?.has_base() {
            return None;
        }
        binding.invocation.as_deref().map_or(Some(0), |call| {
            call.argument_positions
                .iter()
                .position(|&position| position == 0)
        })
    }

    pub(super) const fn estimated_rows(self) -> f64 {
        match self.operation {
            JSONOperation::Path(JSONPathOperation::Query) => 1000.0,
            _ if self.returns_set() => 100.0,
            _ => 0.0,
        }
    }

    pub fn table(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        Self::for_call(name, binding).filter(|f| f.returns_set())
    }

    pub(crate) fn element_column(self) -> Option<&'static str> {
        matches!(self.operation, Elements { .. })
            .then(|| self.entry.argument_names[self.entry.argument_types.len()])
    }

    pub(crate) fn binary(self) -> bool {
        self.entry.argument_types.contains(&(Type::JSONB as i64))
    }

    pub(super) const fn modes(self) -> Option<&'static [&'static str]> {
        match self.operation {
            Each { .. } => Some(&["i", "o", "o"]),
            Elements { .. } => Some(&["i", "o"]),
            _ => None,
        }
    }

    pub(crate) fn columns(self) -> &'static [ColumnType] {
        use ColumnType::{Integer, Text, JSON, JSONB};
        match self.operation {
            Each { text: true } => const { &[Text, Text] },
            Each { .. } if self.binary() => const { &[Text, JSONB] },
            Each { .. } => const { &[Text, JSON] },
            Elements { text: false } if self.binary() => const { &[JSONB] },
            Elements { text: false } => const { &[JSON] },
            JSONOperation::Path(JSONPathOperation::Exists | JSONPathOperation::Match) => {
                const { &[ColumnType::Boolean] }
            }
            JSONOperation::Path(_) => const { &[JSONB] },
            JSONOperation::Record(JSONRecordOperation::Validate) => {
                const { &[ColumnType::Boolean] }
            }
            // The caller supplies the descriptor or the first argument determines it.
            JSONOperation::Record(_) => &[],
            ArrayLength => const { &[Integer] },
            _ => const { &[Text] },
        }
    }
}

const PATH_TYPES: &[i64] = &[
    Type::JSONB as i64,
    Type::JSONPath as i64,
    Type::JSONB as i64,
    Type::Bool as i64,
];
const PATH_ARGUMENTS: &[&str] = &["target", "path", "vars", "silent"];

macro_rules! path_routines {
    ($($id:ident => ($oid:literal, $name:literal, $op:ident, $volatility:literal, $operator:literal)),+ $(,)?) => {
        $(pub(crate) const $id: JSONFunction = JSONFunction {
            operation: JSONOperation::Path(JSONPathOperation::$op),
            operator: $operator,
            all_types: None,
            entry: BuiltinRoutineCatalogEntry {
                argument_names: if $operator { &[] }else{PATH_ARGUMENTS},
                default_arguments: if $operator { 0 }else{2},
                argument_defaults: if $operator{None}else{Some(super::PATH_DEFAULTS)},
                ..super::strict_scalar($oid, $name,
                    if $operator{&[Type::JSONB as i64,Type::JSONPath as i64]}else{PATH_TYPES},
                    match JSONPathOperation::$op{
                        JSONPathOperation::Exists|JSONPathOperation::Match=>Type::Bool as i64,
                        _=>Type::JSONB as i64,
                    }, $volatility, false)
            },
        };)+
        impl JSONFunction {
            const fn path_by_oid(oid:i64)->Option<Self>{
                match oid{$($oid=>Some($id),)+ _=>None}
            }

            fn path_lookup(name:&str)->Option<Self>{
                super::lookup_catalog_name(name, |local|match local{$($name=>Some($id),)+ _=>None})
            }
        }
        pub(super) const PATH_ROUTINES:&[BuiltinRoutineCatalogEntry]=&[$($id.entry,)+];
    };
}

path_routines! {
    PATH_EXISTS_TZ => (1177, "jsonb_path_exists_tz", Exists, "s", false),
    PATH_QUERY_TZ => (1179, "jsonb_path_query_tz", Query, "s", false),
    PATH_ARRAY_TZ => (1180, "jsonb_path_query_array_tz", QueryArray, "s", false),
    PATH_FIRST_TZ => (2023, "jsonb_path_query_first_tz", QueryFirst, "s", false),
    PATH_MATCH_TZ => (2030, "jsonb_path_match_tz", Match, "s", false),
    PATH_EXISTS => (4005, "jsonb_path_exists", Exists, "i", false),
    PATH_QUERY => (4006, "jsonb_path_query", Query, "i", false),
    PATH_ARRAY => (4007, "jsonb_path_query_array", QueryArray, "i", false),
    PATH_FIRST => (4008, "jsonb_path_query_first", QueryFirst, "i", false),
    PATH_MATCH => (4009, "jsonb_path_match", Match, "i", false),
    PATH_EXISTS_OPERATOR => (4010, "jsonb_path_exists_opr", Exists, "i", true),
    PATH_MATCH_OPERATOR => (4011, "jsonb_path_match_opr", Match, "i", true),
}

// The text overloads with a base row have one additional optional parameter.
macro_rules! record_routines {
    ($($oid:literal, $name:literal, $op:ident, [$($input:ident),+], $result:ident;)+) => {
        impl JSONFunction {
            const fn record_by_oid(oid: i64) -> Option<Self> {
                match oid {
                    $($oid => Some(Self {
                        operation: JSONOperation::Record(JSONRecordOperation::$op),
                        operator: false,
                        all_types: None,
                        entry: {
                            let optional = record_routines!(@default $($input),+);
                            BuiltinRoutineCatalogEntry {
                                strict: matches!(JSONRecordOperation::$op, JSONRecordOperation::ToRecord),
                                argument_names: if optional {
                                    &["base", "from_json", "use_json_as_text"]
                                } else {
                                    &[]
                                },
                                default_arguments: optional as usize,
                                argument_defaults: if optional {Some(super::FALSE_NODE)} else {None},
                                ..super::strict_scalar($oid, $name, &[$(Type::$input as i64),+], Type::$result as i64, "s", false)
                            }
                        },
                    }),)+
                    _ => None,
                }
            }

            fn record_lookup(name: &str) -> Option<Self> {
                super::lookup_catalog_name(name, |local| match local {
                    $($name => Self::record_by_oid($oid),)+
                    _ => None,
                })
            }
        }
        pub(super) const RECORD_ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
            $(JSONFunction::record_by_oid($oid).expect("declared JSON record function").entry,)+
        ];
    };
    (@default AnyElement, JSON, Bool) => {true};
    (@default $($input:ident),+) => {false};
}

record_routines! {
    3204, "json_to_record", ToRecord, [JSON], Record;
    3205, "json_to_recordset", ToRecordSet, [JSON], Record;
    3209, "jsonb_populate_record", Populate, [AnyElement, JSONB], AnyElement;
    3475, "jsonb_populate_recordset", PopulateSet, [AnyElement, JSONB], AnyElement;
    3490, "jsonb_to_record", ToRecord, [JSONB], Record;
    3491, "jsonb_to_recordset", ToRecordSet, [JSONB], Record;
    3960, "json_populate_record", Populate, [AnyElement, JSON, Bool], AnyElement;
    3961, "json_populate_recordset", PopulateSet, [AnyElement, JSON, Bool], AnyElement;
    6338, "jsonb_populate_record_valid", Validate, [AnyElement, JSONB], Bool;
}
