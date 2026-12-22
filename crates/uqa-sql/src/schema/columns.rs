//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` column-name and stored-type declaration rules.

use crate::catalog::operators::OperandType;
use crate::{ColumnType, SQLError};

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
    pub(crate) const CHECK_ATTRIBUTES: [Self; 1] = [Self::TableOID];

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

    pub(crate) const fn operand_type(self) -> OperandType {
        self.declaration().1
    }

    pub fn column_type(self) -> &'static ColumnType {
        crate::catalog::type_metadata::builtin_scalar_type(self.operand_type() as u32)
            .expect("every system attribute has a declared scalar type")
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::named_in(name, &Self::ALL)
    }

    pub(crate) fn named_in(name: &str, attributes: &[Self]) -> Option<Self> {
        attributes.iter().copied().find(|attr| attr.name() == name)
    }

    pub(crate) fn check_attribute(name: &str) -> Option<Self> {
        Self::named_in(name, &Self::CHECK_ATTRIBUTES)
    }

    pub fn row_attribute(name: &str) -> Option<Self> {
        Self::from_name(name)
    }
}

pub const TABLE_OID_ATTRIBUTE_NUMBER: i16 = SystemAttribute::TableOID as i16;

/// Bitmapsets offset every attribute by one more than the number of negative system attributes.
pub(crate) fn permission_bit(attribute: i64) -> i64 {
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

pub fn validate_postgres_column_name(name: &str) -> Result<(), SQLError> {
    if is_system_column(name) {
        return Err(SQLError::Routine {
            sqlstate: "42701".into(),
            message: format!("column name \"{name}\" conflicts with a system column name"),
        });
    }
    Ok(())
}

/// `renameatt_internal`: find the original live attribute before checking the destination. Views and standalone composite relations have no system attributes.
pub fn renamed_column_position<'a>(
    relation: &str,
    columns: impl IntoIterator<Item = &'a str>,
    from: &str,
    to: &str,
    has_system_columns: bool,
) -> Result<usize, SQLError> {
    if has_system_columns && is_system_column(from) {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: format!("cannot rename system column \"{from}\""),
        });
    }
    let mut position = None;
    let mut duplicate = false;
    for (index, column) in columns.into_iter().enumerate() {
        if column == from {
            position = Some(index);
        }
        duplicate |= column == to;
    }
    let position = position.ok_or_else(|| SQLError::Routine {
        sqlstate: "42703".into(),
        message: format!("column \"{from}\" does not exist"),
    })?;
    if has_system_columns {
        validate_postgres_column_name(to)?;
    }
    if duplicate {
        return Err(SQLError::Routine {
            sqlstate: "42701".into(),
            message: format!("column \"{to}\" of relation \"{relation}\" already exists"),
        });
    }
    Ok(position)
}

/// `column "x" of relation "t" does not exist`, which `ALTER TABLE` reports for a column the relation lacks.
pub fn undefined_relation_column(table: &str, column: &str) -> SQLError {
    match uqa_core::RelationIdentity::from_legacy_name(table) {
        Ok(relation) => SQLError::Routine {
            sqlstate: "42703".into(),
            message: format!(
                "column \"{column}\" of relation \"{}\" does not exist",
                relation.name
            ),
        },
        Err(error) => SQLError::Internal(format!("resolve ALTER TABLE target `{table}`: {error}")),
    }
}

pub fn validate_postgres_relation_column_type(name: &str, ty: &ColumnType) -> Result<(), SQLError> {
    let pseudo_type = match ty {
        ColumnType::Void | ColumnType::AnyArray | ColumnType::Record | ColumnType::Pseudo(_) => {
            Some(ty.sql_name())
        }
        ColumnType::Array(element) if matches!(element.as_ref(), ColumnType::Pseudo(_)) => {
            return validate_postgres_relation_column_type(name, element);
        }
        ColumnType::Array(element)
            if matches!(
                element.as_ref(),
                ColumnType::Void | ColumnType::AnyArray | ColumnType::Record
            ) =>
        {
            Some(ty.sql_name())
        }
        _ => None,
    };
    if let Some(pseudo_type) = pseudo_type {
        return Err(SQLError::Routine {
            sqlstate: "42P16".into(),
            message: format!("column \"{name}\" has pseudo-type {pseudo_type}"),
        });
    }
    Ok(())
}

/// Append a declared column after checking its name against the existing schema.
pub fn append_registered_column(
    table: &str,
    columns: &mut Vec<crate::ast::ColumnDef>,
    column: crate::ast::ColumnDef,
) -> Result<(), String> {
    if columns.iter().any(|existing| existing.name == column.name) {
        return Err(format!(
            "column `{}` already exists on table `{table}`",
            column.name
        ));
    }
    columns.push(column);
    Ok(())
}

/// Check a DROP target before dependency traversal. Missing `IF EXISTS` targets return false so execution can publish its notice without changing the relation.
pub fn validate_drop_column(
    columns: &[crate::ast::ColumnDef],
    table: &str,
    column: &str,
    if_exists: bool,
) -> Result<bool, SQLError> {
    if is_system_column(column) {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: format!("cannot drop system column \"{column}\""),
        });
    }
    if columns.iter().any(|definition| definition.name == column) {
        return Ok(true);
    }
    if if_exists {
        Ok(false)
    } else {
        Err(undefined_relation_column(table, column))
    }
}

/// The notice for a missing column, using the unqualified name of the already bound relation.
pub fn missing_drop_column_notice(table: &str, column: &str) -> crate::SQLNotice {
    crate::SQLNotice::notice(format!(
        "column \"{column}\" of relation \"{table}\" does not exist, skipping"
    ))
}

/// The column an `ALTER TABLE ... ALTER COLUMN` action names, as `get_attnum` finds it for `ATExecColumnDefault` and its siblings.
pub fn altered_column<'a>(
    table: &str,
    columns: &'a [crate::ast::ColumnDef],
    column: &str,
) -> Result<&'a crate::ast::ColumnDef, SQLError> {
    columns
        .iter()
        .find(|definition| definition.name == column)
        .ok_or_else(|| missing_altered_column(table, column))
}

/// The error for an `ALTER COLUMN` target that is not a column of the relation: every relation has the system columns, which cannot be altered, and any other name does not exist.
pub fn missing_altered_column(table: &str, column: &str) -> SQLError {
    if is_system_column(column) {
        return SQLError::Routine {
            sqlstate: "0A000".into(),
            message: format!("cannot alter system column \"{column}\""),
        };
    }
    undefined_relation_column(table, column)
}

/// `ATExecColumnDefault`'s checks of the column whose default `SET DEFAULT` (`setting`) or `DROP DEFAULT` changes: an identity column takes its values from its sequence and a generated column from its expression.
pub fn validate_default_change(
    table: &str,
    column: &crate::ast::ColumnDef,
    setting: bool,
) -> Result<(), SQLError> {
    let relation = uqa_core::RelationIdentity::from_legacy_name(table).map_err(|error| {
        SQLError::Internal(format!("resolve ALTER TABLE target `{table}`: {error}"))
    })?;
    if column
        .auto_increment
        .as_ref()
        .is_some_and(crate::ast::AutoIncrement::is_identity)
    {
        return Err(SQLError::Diagnostic {
            sqlstate: "42601".into(),
            message: format!(
                "column \"{}\" of relation \"{}\" is an identity column",
                column.name, relation.name
            ),
            detail: None,
            hint: (!setting)
                .then(|| "Use ALTER TABLE ... ALTER COLUMN ... DROP IDENTITY instead.".into()),
        });
    }
    if let Some(generated) = &column.generated {
        let hint = if setting {
            Some("Use ALTER TABLE ... ALTER COLUMN ... SET EXPRESSION instead.")
        } else if generated.kind == crate::ast::GeneratedColumnKind::Stored {
            Some("Use ALTER TABLE ... ALTER COLUMN ... DROP EXPRESSION instead.")
        } else {
            None
        };
        return Err(SQLError::Diagnostic {
            sqlstate: "42601".into(),
            message: format!(
                "column \"{}\" of relation \"{}\" is a generated column",
                column.name, relation.name
            ),
            detail: None,
            hint: hint.map(Into::into),
        });
    }
    Ok(())
}

pub mod addition;

pub mod publication;

pub mod alteration;

pub mod removal_metadata;

pub mod type_target;

pub mod type_transform;
