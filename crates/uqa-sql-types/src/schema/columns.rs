//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` column-name and stored-type declaration rules.

use crate::catalog::operators::OperandType;
use crate::ColumnType;

/// A physical attribute of a table row, numbered as in `PostgreSQL`'s `sysattr.h`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(i16)]
pub enum SystemAttribute {
    TupleLocation = -1,
    InsertingTransaction = -2,
    InsertingCommand = -3,
    DeletingTransaction = -4,
    DeletingCommand = -5,
    TableOID = -6,
}

impl SystemAttribute {
    pub const ALL: [Self; 6] = [
        Self::TableOID,
        Self::InsertingTransaction,
        Self::InsertingCommand,
        Self::DeletingTransaction,
        Self::DeletingCommand,
        Self::TupleLocation,
    ];

    /// Attributes supplied by a physical table generation and its stored row versions.
    pub const ROW_ATTRIBUTES: [Self; Self::ALL.len()] = Self::ALL;

    /// System attributes visible from a table CHECK constraint.
    pub const CHECK_ATTRIBUTES: [Self; 1] = [Self::TableOID];

    const fn declaration(self) -> (&'static str, OperandType) {
        match self {
            Self::TupleLocation => ("ctid", OperandType::Tid),
            Self::InsertingTransaction => ("xmin", OperandType::Xid),
            Self::InsertingCommand => ("cmin", OperandType::Cid),
            Self::DeletingTransaction => ("xmax", OperandType::Xid),
            Self::DeletingCommand => ("cmax", OperandType::Cid),
            Self::TableOID => ("tableoid", OperandType::Oid),
        }
    }

    pub const fn name(self) -> &'static str {
        self.declaration().0
    }

    pub const fn operand_type(self) -> OperandType {
        self.declaration().1
    }

    pub fn column_type(self) -> &'static ColumnType {
        crate::catalog::type_metadata::builtin_scalar_type(self.operand_type() as u32)
            .expect("every system attribute has a declared scalar type")
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::named_in(name, &Self::ALL)
    }

    pub fn named_in(name: &str, attributes: &[Self]) -> Option<Self> {
        attributes.iter().copied().find(|attr| attr.name() == name)
    }

    pub fn check_attribute(name: &str) -> Option<Self> {
        Self::named_in(name, &Self::CHECK_ATTRIBUTES)
    }

    pub fn row_attribute(name: &str) -> Option<Self> {
        Self::from_name(name)
    }
}

pub const TABLE_OID_ATTRIBUTE_NUMBER: i16 = SystemAttribute::TableOID as i16;

/// Bitmapsets offset every attribute by one more than the number of negative system attributes.
pub fn permission_bit(attribute: i64) -> i64 {
    attribute + i64::try_from(SystemAttribute::ALL.len()).expect("system attribute count") + 1
}

pub const POSTGRES_SYSTEM_COLUMNS: [&str; SystemAttribute::ALL.len()] = {
    let mut names = [""; SystemAttribute::ALL.len()];
    let mut position = 0;
    while position < names.len() {
        names[position] = SystemAttribute::ALL[position].name();
        position += 1;
    }
    names
};

pub fn system_attribute_name(number: i64) -> Option<&'static str> {
    SystemAttribute::ALL
        .into_iter()
        .find(|attr| i64::from(*attr as i16) == number)
        .map(SystemAttribute::name)
}

pub fn is_system_column(name: &str) -> bool {
    POSTGRES_SYSTEM_COLUMNS.contains(&name)
}

/// System attributes occupy the consecutive negative attribute numbers immediately below zero.
pub fn is_system_attribute_number(number: i64) -> bool {
    system_attribute_name(number).is_some()
}
