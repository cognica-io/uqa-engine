//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Input, operation and OUT fields for `PostgreSQL` JSON inspection and expansion.

use super::BuiltinRoutineCatalogEntry;
use crate::{ast::FunctionBinding, catalog::operators::OperandType as Type, ColumnType};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JSONOperation {
    TypeOf,
    ArrayLength,
    Keys,
    Elements { text: bool },
    Each { text: bool },
}

#[derive(Clone, Copy, Debug)]
pub struct JSONFunction {
    pub entry: BuiltinRoutineCatalogEntry,
    pub operation: JSONOperation,
    pub(super) all_types: Option<&'static [i64]>,
}

macro_rules! json_routines {
    ($($id:ident => ($oid:literal, $name:literal, $input:ident, $output:ident, $operation:expr $(, $value:ident)?)),+ $(,)?) => {
        $(pub(crate) const $id: JSONFunction = JSONFunction {
            operation: $operation,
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
            pub(super) const fn by_oid(oid: i64) -> Option<Self> {
                match oid {
                    $($oid => Some($id),)+
                    _ => None,
                }
            }

            pub fn lookup(name: &str) -> Option<Self> {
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
    TYPE => (3968, "json_typeof", Json, Text, TypeOf),
    BINARY_TYPE => (3210, "jsonb_typeof", JsonB, Text, TypeOf),
    LENGTH => (3956, "json_array_length", Json, Int4, ArrayLength),
    BINARY_LENGTH => (3207, "jsonb_array_length", JsonB, Int4, ArrayLength),
    KEYS => (3957, "json_object_keys", Json, Text, Keys),
    BINARY_KEYS => (3931, "jsonb_object_keys", JsonB, Text, Keys),
    ELEMENTS => (3955, "json_array_elements", Json, Json, Elements { text: false }, Json),
    BINARY_ELEMENTS => (3219, "jsonb_array_elements", JsonB, JsonB, Elements { text: false }, JsonB),
    ELEMENTS_TEXT => (3969, "json_array_elements_text", Json, Text, Elements { text: true }, Text),
    BINARY_ELEMENTS_TEXT => (3465, "jsonb_array_elements_text", JsonB, Text, Elements { text: true }, Text),
    EACH => (3958, "json_each", Json, Record, Each { text: false }, Json),
    BINARY_EACH => (3208, "jsonb_each", JsonB, Record, Each { text: false }, JsonB),
    EACH_TEXT => (3959, "json_each_text", Json, Record, Each { text: true }, Text),
    BINARY_EACH_TEXT => (3932, "jsonb_each_text", JsonB, Record, Each { text: true }, Text),
}

impl JSONFunction {
    pub fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        super::operation_for_call(name, binding, Self::by_oid, Self::lookup)
    }

    pub const fn returns_set(self) -> bool {
        matches!(self.operation, Keys | Elements { .. } | Each { .. })
    }

    pub fn table(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        Self::for_call(name, binding).filter(|f| f.returns_set())
    }

    pub(crate) fn element_column(self) -> Option<&'static str> {
        matches!(self.operation, Elements { .. })
            .then(|| self.entry.argument_names[self.entry.argument_types.len()])
    }

    pub(crate) fn binary(self) -> bool {
        self.entry.argument_types[0] == Type::JsonB as i64
    }

    pub(super) const fn modes(self) -> Option<&'static [&'static str]> {
        match self.operation {
            Each { .. } => Some(&["i", "o", "o"]),
            Elements { .. } => Some(&["i", "o"]),
            _ => None,
        }
    }

    pub(crate) fn columns(self) -> &'static [ColumnType] {
        use ColumnType::{Integer, Json, JsonB, Text};
        match self.operation {
            Each { text: true } => const { &[Text, Text] },
            Each { .. } if self.binary() => const { &[Text, JsonB] },
            Each { .. } => const { &[Text, Json] },
            Elements { text: false } if self.binary() => const { &[JsonB] },
            Elements { text: false } => const { &[Json] },
            ArrayLength => const { &[Integer] },
            _ => const { &[Text] },
        }
    }
}
