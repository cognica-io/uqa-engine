//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation persistence, view options, and sequence lifecycle nodes.

use super::{AclRoleSpecification, RoleSpecification};
use serde::{Deserialize, Serialize};

/// `PostgreSQL`'s `pg_class.relpersistence` contract.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RelationPersistence {
    #[default]
    Permanent,
    Unlogged,
    Temporary,
}

impl RelationPersistence {
    #[must_use]
    pub const fn catalog_code(self) -> &'static str {
        match self {
            Self::Permanent => "p",
            Self::Unlogged => "u",
            Self::Temporary => "t",
        }
    }
}

/// `ON COMMIT` behavior retained with a temporary table definition.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OnCommitAction {
    #[default]
    PreserveRows,
    DeleteRows,
    Drop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlterViewKind {
    View,
    MaterializedView,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlterViewAction {
    Set(Vec<(String, String)>),
    Reset(Vec<String>),
    OwnerTo(RoleSpecification),
    RenameTo(String),
    RenameColumn { from: String, to: String },
    SetSchema(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlterViewStmt {
    pub name: String,
    pub kind: AlterViewKind,
    pub if_exists: bool,
    pub action: AlterViewAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropColumnAction {
    pub name: String,
    pub if_exists: bool,
    pub cascade: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropConstraintAction {
    pub name: String,
    pub if_exists: bool,
    pub cascade: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlterForeignTableAction {
    DropColumns(Vec<DropColumnAction>),
    DropConstraints(Vec<DropConstraintAction>),
    OwnerTo(RoleSpecification),
    RenameTo(String),
    SetSchema(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlterForeignTableStmt {
    pub name: String,
    pub if_exists: bool,
    pub action: AlterForeignTableAction,
}

#[derive(Serialize, Deserialize)]
pub(in crate::ast) struct AlterForeignTableStmtSerde {
    pub(in crate::ast) name: String,
    pub(in crate::ast) if_exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::ast) owner: Option<RoleSpecification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::ast) rename_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::ast) set_schema: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::ast) drop_columns: Option<Vec<DropColumnAction>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::ast) drop_constraints: Option<Vec<DropConstraintAction>>,
}

impl Serialize for AlterForeignTableStmt {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut value = AlterForeignTableStmtSerde {
            name: self.name.clone(),
            if_exists: self.if_exists,
            owner: None,
            rename_to: None,
            set_schema: None,
            drop_columns: None,
            drop_constraints: None,
        };
        match &self.action {
            AlterForeignTableAction::OwnerTo(owner) => value.owner = Some(owner.clone()),
            AlterForeignTableAction::RenameTo(name) => value.rename_to = Some(name.clone()),
            AlterForeignTableAction::SetSchema(schema) => value.set_schema = Some(schema.clone()),
            AlterForeignTableAction::DropColumns(columns) => {
                value.drop_columns = Some(columns.clone());
            }
            AlterForeignTableAction::DropConstraints(constraints) => {
                value.drop_constraints = Some(constraints.clone());
            }
        }
        value.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AlterForeignTableStmt {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = AlterForeignTableStmtSerde::deserialize(deserializer)?;
        Self::try_from(value).map_err(serde::de::Error::custom)
    }
}

impl TryFrom<AlterForeignTableStmtSerde> for AlterForeignTableStmt {
    type Error = &'static str;

    fn try_from(value: AlterForeignTableStmtSerde) -> Result<Self, Self::Error> {
        let action = match (
            value.owner,
            value.rename_to,
            value.set_schema,
            value.drop_columns,
            value.drop_constraints,
        ) {
            (Some(owner), None, None, None, None) => AlterForeignTableAction::OwnerTo(owner),
            (None, Some(name), None, None, None) => AlterForeignTableAction::RenameTo(name),
            (None, None, Some(schema), None, None) => AlterForeignTableAction::SetSchema(schema),
            (None, None, None, Some(columns), None) if !columns.is_empty() => {
                AlterForeignTableAction::DropColumns(columns)
            }
            (None, None, None, None, Some(constraints)) if !constraints.is_empty() => {
                AlterForeignTableAction::DropConstraints(constraints)
            }
            (Some(_), Some(_), None, None, None) => {
                return Err("ALTER FOREIGN TABLE cannot contain both owner and rename_to");
            }
            _ => {
                return Err("ALTER FOREIGN TABLE requires exactly one of owner, rename_to, set_schema or a nonempty drop_columns/drop_constraints list");
            }
        };
        Ok(Self {
            name: value.name,
            if_exists: value.if_exists,
            action,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSequence {
    pub name: String,
    pub if_not_exists: bool,
    pub start: i64,
    pub increment: i64,
    #[serde(default)]
    pub persistence: RelationPersistence,
    #[serde(default)]
    pub data_type: SequenceDataType,
    /// Concrete bounds are written by current compilers. `None` is retained for backward-compatible plans and means the `PostgreSQL` default for the declared type and increment direction.
    #[serde(default)]
    pub min_value: Option<i64>,
    #[serde(default)]
    pub max_value: Option<i64>,
    #[serde(default)]
    pub cycle: bool,
    #[serde(default = "default_sequence_cache_size")]
    pub cache_size: i64,
    #[serde(default)]
    pub ownership: SequenceOwnership,
    /// `RESTART [WITH value]`: the value the first `nextval` returns, instead of the start.
    #[serde(default)]
    pub restart: SequenceRestart,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SequenceDataType {
    SmallInt,
    Integer,
    #[default]
    BigInt,
}

const fn default_sequence_cache_size() -> i64 {
    1
}

impl SequenceDataType {
    #[must_use]
    pub const fn column_type(self) -> super::ColumnType {
        match self {
            Self::SmallInt => super::ColumnType::SmallInteger,
            Self::Integer => super::ColumnType::Integer,
            Self::BigInt => super::ColumnType::BigInteger,
        }
    }

    #[must_use]
    pub const fn sql_name(self) -> &'static str {
        match self {
            Self::SmallInt => "smallint",
            Self::Integer => "integer",
            Self::BigInt => "bigint",
        }
    }

    #[must_use]
    pub const fn bounds(self) -> (i64, i64) {
        match self {
            Self::SmallInt => (i16::MIN as i64, i16::MAX as i64),
            Self::Integer => (i32::MIN as i64, i32::MAX as i64),
            Self::BigInt => (i64::MIN, i64::MAX),
        }
    }
}

/// Physical restart action carried by `ALTER SEQUENCE`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SequenceRestart {
    /// No `RESTART` clause was specified.
    #[default]
    Unchanged,
    /// Bare `RESTART`; allocate the configured start value next.
    FromStart,
    /// `RESTART WITH value`; allocate the supplied value next.
    With(i64),
}

/// `ALTER SEQUENCE` bound action, distinguishing omission from `NO MINVALUE` or `NO MAXVALUE`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SequenceBound {
    #[default]
    Unchanged,
    Default,
    Value(i64),
}

/// `OWNED BY` action carried by `CREATE SEQUENCE` and `ALTER SEQUENCE`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SequenceOwnership {
    /// No ownership clause was specified. On `CREATE SEQUENCE` this creates an unowned sequence; on `ALTER SEQUENCE` it preserves the current dependency.
    #[default]
    Unchanged,
    /// Explicit `OWNED BY NONE`.
    Unowned,
    /// A table relation and one of its columns. The engine resolves both names to stable catalog object identities before persisting the dependency.
    Column { table: String, column: String },
}

/// Name or namespace lifecycle action carried by `ALTER SEQUENCE`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SequenceLifecycle {
    /// No name or namespace change was specified.
    #[default]
    Unchanged,
    RenameTo {
        name: String,
    },
    SetSchema {
        schema: String,
    },
}

fn deserialize_sequence_restart<'de, D>(deserializer: D) -> Result<SequenceRestart, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    enum Current {
        Unchanged,
        FromStart,
        With(i64),
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Representation {
        Current(Current),
        // Before SequenceRestart existed this field was
        // Option<Option<i64>>, serialized as null or an integer.
        Legacy(Option<i64>),
    }

    Ok(match Representation::deserialize(deserializer)? {
        Representation::Current(Current::Unchanged) | Representation::Legacy(None) => {
            SequenceRestart::Unchanged
        }
        Representation::Current(Current::FromStart) => SequenceRestart::FromStart,
        Representation::Current(Current::With(value)) | Representation::Legacy(Some(value)) => {
            SequenceRestart::With(value)
        }
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AlterSequence {
    pub name: String,
    /// `ALTER SEQUENCE IF EXISTS` suppresses only a missing sequence.
    #[serde(default)]
    pub if_exists: bool,
    /// `RESTART [WITH n]`, preserving omitted, bare, and explicit forms.
    #[serde(default, deserialize_with = "deserialize_sequence_restart")]
    pub restart: SequenceRestart,
    pub increment: Option<i64>,
    pub start: Option<i64>,
    #[serde(default)]
    pub data_type: Option<SequenceDataType>,
    #[serde(default)]
    pub min_value: SequenceBound,
    #[serde(default)]
    pub max_value: SequenceBound,
    #[serde(default)]
    pub cycle: Option<bool>,
    pub cache_size: Option<i64>,
    #[serde(default)]
    pub ownership: SequenceOwnership,
    /// `SET LOGGED` or `SET UNLOGGED`. Temporary is never a valid requested target state.
    #[serde(default)]
    pub persistence: Option<RelationPersistence>,
    /// `OWNER TO role`, distinct from column ownership expressed by `OWNED BY`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_owner: Option<RoleSpecification>,
    /// `RENAME TO` or `SET SCHEMA`, kept distinct from definition changes.
    #[serde(default)]
    pub lifecycle: SequenceLifecycle,
}

/// One requested sequence privilege. Unsupported names survive compilation so execution can preserve `PostgreSQL` target- and role-resolution precedence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SequencePrivilege {
    Select,
    Update,
    Usage,
    ColumnsUnsupported,
    Unsupported(String),
}

/// One table privilege and its optional column list. Unsupported names and column forms survive compilation so execution can preserve `PostgreSQL` object- and role-resolution precedence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TablePrivilegeSpec {
    pub privilege: TablePrivilege,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<String>,
}

/// One requested ordinary-table privilege.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TablePrivilege {
    Select,
    Insert,
    Update,
    Delete,
    Truncate,
    References,
    Trigger,
    Maintain,
    Usage,
    Unsupported(String),
    Unrecognized(String),
}

/// Targets of table-shaped privilege lists. Large object addresses retain their numeric input until object resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GrantTableTarget {
    Relations { names: Vec<String> },
    AllTablesInSchemas { schemas: Vec<String> },
    LargeObjects { oid_literals: Vec<String> },
    Parameters { names: Vec<String> },
}

/// Dependency behavior for ordinary-table privilege revocation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TableRevokeBehavior {
    #[default]
    Restrict,
    Cascade,
}

/// `GRANT` or `REVOKE` of privileges on ordinary tables. An empty privilege list records `ALL PRIVILEGES` so explicit sequence targets can expand against their own privilege set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantTableStmt {
    pub is_grant: bool,
    pub grant_option: bool,
    pub grant_option_only: bool,
    pub privileges: Vec<TablePrivilegeSpec>,
    pub target: GrantTableTarget,
    pub grantees: Vec<AclRoleSpecification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grantor: Option<RoleSpecification>,
    #[serde(default)]
    pub revoke_behavior: TableRevokeBehavior,
}

/// Relation targets carried by `GRANT` or `REVOKE` for sequences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GrantSequenceTarget {
    Sequences { names: Vec<String> },
    AllSequencesInSchemas { schemas: Vec<String> },
}

/// Dependency behavior for sequence privilege revocation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SequenceRevokeBehavior {
    #[default]
    Restrict,
    Cascade,
}

/// `GRANT` or `REVOKE` of `USAGE`, `SELECT`, and `UPDATE` on sequences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantSequenceStmt {
    pub is_grant: bool,
    pub grant_option: bool,
    pub grant_option_only: bool,
    pub privileges: Vec<SequencePrivilege>,
    pub target: GrantSequenceTarget,
    pub grantees: Vec<AclRoleSpecification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grantor: Option<RoleSpecification>,
    #[serde(default)]
    pub revoke_behavior: SequenceRevokeBehavior,
}

/// One requested database privilege. Unsupported names survive compilation so execution can preserve `PostgreSQL` target- and role-resolution precedence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DatabasePrivilege {
    Connect,
    Create,
    Temporary,
    Unsupported(String),
}

/// Dependency behavior for database privilege revocation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DatabaseRevokeBehavior {
    #[default]
    Restrict,
    Cascade,
}

/// `GRANT` or `REVOKE` of `CONNECT`, `CREATE`, and `TEMPORARY` on databases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantDatabaseStmt {
    pub is_grant: bool,
    pub grant_option: bool,
    pub grant_option_only: bool,
    pub privileges: Vec<DatabasePrivilege>,
    pub databases: Vec<String>,
    pub grantees: Vec<AclRoleSpecification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grantor: Option<RoleSpecification>,
    #[serde(default)]
    pub revoke_behavior: DatabaseRevokeBehavior,
}

/// One requested schema privilege. Unsupported names survive compilation so execution can preserve `PostgreSQL` target- and role-resolution precedence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SchemaPrivilege {
    Usage,
    Create,
    Unsupported(String),
}

/// Dependency behavior for schema privilege revocation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SchemaRevokeBehavior {
    #[default]
    Restrict,
    Cascade,
}

/// `GRANT` or `REVOKE` of `USAGE` and `CREATE` on schemas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantSchemaStmt {
    pub is_grant: bool,
    pub grant_option: bool,
    pub grant_option_only: bool,
    pub privileges: Vec<SchemaPrivilege>,
    pub schemas: Vec<String>,
    pub grantees: Vec<AclRoleSpecification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grantor: Option<RoleSpecification>,
    #[serde(default)]
    pub revoke_behavior: SchemaRevokeBehavior,
}
