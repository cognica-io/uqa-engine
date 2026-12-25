//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::SQLError;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum IntegerWidth {
    SmallInt,
    Integer,
    BigInt,
}

impl From<IntegerWidth> for crate::ColumnType {
    fn from(width: IntegerWidth) -> Self {
        match width {
            IntegerWidth::SmallInt => Self::SmallInteger,
            IntegerWidth::Integer => Self::Integer,
            IntegerWidth::BigInt => Self::BigInteger,
        }
    }
}

impl IntegerWidth {
    /// A selected catalog type retains its identity even if a built-in has the same local name.
    pub fn for_scalar(ty: &crate::ColumnType) -> Option<Self> {
        match ty {
            crate::ColumnType::SmallInteger => Some(Self::SmallInt),
            crate::ColumnType::Integer => Some(Self::Integer),
            crate::ColumnType::BigInteger => Some(Self::BigInt),
            crate::ColumnType::Named(name) => integer_width_for_type(name),
            _ => None,
        }
    }

    pub fn contains(self, value: i64) -> bool {
        match self {
            Self::SmallInt => i16::try_from(value).is_ok(),
            Self::Integer => i32::try_from(value).is_ok(),
            Self::BigInt => true,
        }
    }

    pub fn out_of_range(self) -> SQLError {
        out_of_range(&crate::ColumnType::from(self).regtype_name())
    }
}

#[must_use]
pub fn integer_width_for_literal(value: i64) -> IntegerWidth {
    if i32::try_from(value).is_ok() {
        IntegerWidth::Integer
    } else {
        IntegerWidth::BigInt
    }
}

#[must_use]
pub fn integer_width_for_type(ty: &str) -> Option<IntegerWidth> {
    let ty = ty.trim();
    [
        (
            IntegerWidth::SmallInt,
            &["smallint", "int2", "pg_catalog.int2"][..],
        ),
        (
            IntegerWidth::Integer,
            &[
                "integer",
                "int",
                "int4",
                "serial",
                "serial4",
                "pg_catalog.int4",
            ][..],
        ),
        (
            IntegerWidth::BigInt,
            &["bigint", "int8", "bigserial", "serial8", "pg_catalog.int8"][..],
        ),
    ]
    .into_iter()
    .find_map(|(width, names)| {
        names
            .iter()
            .any(|name| ty.eq_ignore_ascii_case(name))
            .then_some(width)
    })
}
pub fn out_of_range(type_name: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "22003".into(),
        message: format!("{type_name} out of range"),
    }
}

impl IntegerWidth {
    /// `PostgreSQL` sign-extends int2 to int4, preserves int4's bits and range-checks int8.
    pub fn cast_to_oid(self, value: i64) -> Result<u32, SQLError> {
        match self {
            Self::SmallInt => i16::try_from(value)
                .map(|number| i32::from(number).cast_unsigned())
                .map_err(|_| out_of_range("smallint")),
            Self::Integer => i32::try_from(value)
                .map(i32::cast_unsigned)
                .map_err(|_| out_of_range("integer")),
            Self::BigInt => u32::try_from(value).map_err(|_| SQLError::Routine {
                sqlstate: "22003".into(),
                message: "OID out of range".into(),
            }),
        }
    }
}
