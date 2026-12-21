//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The checks of a PRIMARY KEY or UNIQUE constraint's declaration and of its index, in the order `PostgreSQL`'s `transformIndexConstraint` and `DefineIndex` apply them.

use crate::ast::{
    ColumnDef, ColumnType, GeneratedColumnKind, PartitionSpec, TableKeyConstraint,
    TableKeyConstraintKind,
};
use crate::catalog::access_methods::{resolve_index_method, AccessMethod, BTREE, GIST};
use crate::catalog::index::operator_classes::{
    builtin_operator_classes, missing_operator_class, require_default_btree_operator_class,
};
pub use crate::schema::columns::is_system_column;
use crate::schema::columns::SystemAttribute;
use crate::SQLError;

/// `column "c" named in key does not exist`, for a key or included column that the relation lacks.
pub fn missing_key_column(column: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42703".into(),
        message: format!("column \"{column}\" named in key does not exist"),
    }
}

/// A key column named twice in one key.
pub fn repeated_key_column(kind: TableKeyConstraintKind, column: &str) -> SQLError {
    let constraint = match kind {
        TableKeyConstraintKind::PrimaryKey => "primary key",
        TableKeyConstraintKind::Unique => "unique",
    };
    SQLError::Routine {
        sqlstate: "42701".into(),
        message: format!("column \"{column}\" appears twice in {constraint} constraint"),
    }
}

/// A second primary key, reported with the relation's own name.
pub fn multiple_primary_keys(table: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42P16".into(),
        message: format!("multiple primary keys for table \"{table}\" are not allowed"),
    }
}

/// The `WITHOUT OVERLAPS` column of a key must be a range or multirange column; a system column never is.
pub fn validate_overlaps_column(column: &str, ty: Option<&ColumnType>) -> Result<(), SQLError> {
    if matches!(ty, Some(ColumnType::Range(_) | ColumnType::Multirange(_))) {
        return Ok(());
    }
    Err(SQLError::Routine {
        sqlstate: "42804".into(),
        message: format!(
            "column \"{column}\" in WITHOUT OVERLAPS is not a range or multirange type"
        ),
    })
}

/// A `WITHOUT OVERLAPS` key compares at least one column by equality besides its period.
pub fn validate_overlaps_key_length(key: &TableKeyConstraint) -> Result<(), SQLError> {
    if !key.without_overlaps || key.columns.len() >= 2 {
        return Ok(());
    }
    Err(SQLError::Routine {
        sqlstate: "42601".into(),
        message: "constraint using WITHOUT OVERLAPS needs at least two columns".into(),
    })
}

/// What owns an index, which names the index in an attribute error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexOwner {
    Key(TableKeyConstraintKind),
    Index,
}

/// A system column's declared type must have a default operator class for the selected index method.
pub fn resolve_system_key_attribute(name: &str, access_method: &str) -> Result<(), SQLError> {
    let Some(attribute) = SystemAttribute::from_name(name) else {
        return Ok(());
    };
    require_system_key_class(attribute, resolve_index_method(access_method)?)
}

pub(crate) fn require_system_key_class(
    attribute: SystemAttribute,
    method: AccessMethod,
) -> Result<(), SQLError> {
    let ty = attribute.operand_type();
    if builtin_operator_classes()
        .any(|class| class.default && class.method == method.oid.0 && class.input == ty as u32)
    {
        Ok(())
    } else {
        Err(missing_operator_class(ty.catalog_name(), method.name))
    }
}

/// `DefineIndex` builds no index on a system column or on a virtual generated column. `columns` are the relation's columns, and a name outside them is a system column, which the index's attributes have already been resolved to.
pub fn validate_index_attribute(
    columns: &[ColumnDef],
    name: &str,
    owner: IndexOwner,
) -> Result<(), SQLError> {
    let Some(column) = columns.iter().find(|column| column.name == name) else {
        if is_system_column(name) {
            return Err(system_column_index());
        }
        return Err(SQLError::Internal(format!(
            "index attribute `{name}` is not a column"
        )));
    };
    if column
        .generated
        .as_ref()
        .is_some_and(|generated| generated.kind == GeneratedColumnKind::Virtual)
    {
        let message = match owner {
            IndexOwner::Key(TableKeyConstraintKind::PrimaryKey) => {
                "primary keys on virtual generated columns are not supported"
            }
            IndexOwner::Key(TableKeyConstraintKind::Unique) => {
                "unique constraints on virtual generated columns are not supported"
            }
            IndexOwner::Index => "indexes on virtual generated columns are not supported",
        };
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: message.into(),
        });
    }
    Ok(())
}

/// `index creation on system columns is not supported`.
pub fn system_column_index() -> SQLError {
    SQLError::Routine {
        sqlstate: "0A000".into(),
        message: "index creation on system columns is not supported".into(),
    }
}

/// The relation a key's index is built on.
pub struct KeyRelation<'a> {
    /// The relation's catalog name.
    pub table: &'a str,
    pub columns: &'a [ColumnDef],
    /// The relation's own partition key, when it is partitioned.
    pub partition: Option<&'a PartitionSpec>,
    /// The relation already has a primary key that a new one would conflict with: `index_check_primary_key` looks for one when ALTER TABLE adds the key or a partition declares it.
    pub has_primary_key: bool,
}

/// Validate a key as `DefineIndex` does before it builds the key's index on `relation`: the index's attributes are resolved in order, key columns before included columns; then a second primary key, the partition key, and each attribute as one an index can hold.
pub fn validate_key_definition(
    relation: &KeyRelation<'_>,
    key: &TableKeyConstraint,
) -> Result<(), SQLError> {
    validate_definition(relation, key, false)
}

/// An ALTER primary key requires the generated or original NOT NULL constraints to still exist when its index is defined.
pub fn validate_added_key_definition(
    relation: &KeyRelation<'_>,
    key: &TableKeyConstraint,
) -> Result<(), SQLError> {
    validate_definition(relation, key, true)
}

fn validate_definition(
    relation: &KeyRelation<'_>,
    key: &TableKeyConstraint,
    require_not_null: bool,
) -> Result<(), SQLError> {
    let declared = |name: &str| relation.columns.iter().any(|column| column.name == name);
    let access_method = if key.without_overlaps { GIST } else { BTREE };
    for name in &key.columns {
        if let Some(column) = relation.columns.iter().find(|column| column.name == *name) {
            if access_method == BTREE {
                require_default_btree_operator_class(&column.ty)?;
            }
            continue;
        }
        let attribute = SystemAttribute::from_name(name).ok_or_else(|| missing_key_column(name))?;
        require_system_key_class(attribute, access_method)?;
    }
    if let Some(name) = key
        .included_columns
        .iter()
        .find(|name| !declared(name) && !is_system_column(name))
    {
        return Err(missing_key_column(name));
    }
    if key.kind == TableKeyConstraintKind::PrimaryKey && relation.has_primary_key {
        let local = uqa_core::RelationIdentity::from_legacy_name(relation.table)
            .map_err(SQLError::Internal)?;
        return Err(multiple_primary_keys(&local.name));
    }
    if require_not_null && key.kind == TableKeyConstraintKind::PrimaryKey {
        for name in &key.columns {
            if relation
                .columns
                .iter()
                .any(|column| column.name == *name && !column.not_null)
            {
                return Err(SQLError::Routine {
                    sqlstate: "42P16".into(),
                    message: format!("primary key column \"{name}\" is not marked NOT NULL"),
                });
            }
        }
    }
    if let Some(partition) = relation.partition {
        crate::schema::indexes::unique::validate_partitioned_key_constraint(
            relation.table,
            key,
            partition,
        )?;
    }
    for name in key.columns.iter().chain(&key.included_columns) {
        validate_index_attribute(relation.columns, name, IndexOwner::Key(key.kind))?;
    }
    Ok(())
}

/// A partition below the relation a key is defined on. `DefineIndex` visits each partition after its parent, siblings in partition bound order.
pub struct KeyPartition<'a> {
    pub table: &'a str,
    /// The partition's own partition key, when it is partitioned.
    pub partition: Option<&'a PartitionSpec>,
    /// The partition's keys before the new key reaches it.
    pub keys: &'a [TableKeyConstraint],
}

/// How a partition receives a key defined on its ancestor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionKeyIndex {
    /// The partition has an equivalent key, whose index becomes the partition's index of the new key.
    Adopted,
    /// The partition builds a new index for the key.
    Created,
}

/// A partition adopts an available constraint index with the required shape. The local constraint keeps its own kind. For any other partition `DefineIndex` builds a new index: a primary key must not meet the partition's own primary key, and the key must hold the partition's own partition key columns.
pub fn define_partition_key(
    partition: &KeyPartition<'_>,
    key: &TableKeyConstraint,
) -> Result<PartitionKeyIndex, SQLError> {
    if partition
        .keys
        .iter()
        .any(|existing| same_index(existing, key))
    {
        return Ok(PartitionKeyIndex::Adopted);
    }
    if key.kind == TableKeyConstraintKind::PrimaryKey
        && partition
            .keys
            .iter()
            .any(|existing| existing.kind == TableKeyConstraintKind::PrimaryKey)
    {
        let local = uqa_core::RelationIdentity::from_legacy_name(partition.table)
            .map_err(SQLError::Internal)?;
        return Err(multiple_primary_keys(&local.name));
    }
    if let Some(spec) = partition.partition {
        crate::schema::indexes::unique::validate_partitioned_key_constraint(
            partition.table,
            key,
            spec,
        )?;
    }
    Ok(PartitionKeyIndex::Created)
}

/// The keys one statement declares, in the order `transformIndexConstraints` builds their indexes: the primary key first, and a key whose index would repeat an earlier key's index dropped, giving its name to that key when the earlier key has none.
pub fn index_order(mut keys: Vec<TableKeyConstraint>) -> Vec<TableKeyConstraint> {
    let mut ordered = Vec::with_capacity(keys.len());
    if let Some(position) = keys
        .iter()
        .position(|key| key.kind == TableKeyConstraintKind::PrimaryKey)
    {
        ordered.push(keys.remove(position));
    }
    for key in keys {
        match ordered
            .iter_mut()
            .find(|prior: &&mut TableKeyConstraint| same_index(prior, &key))
        {
            Some(prior) => {
                if prior.name.is_none() {
                    prior.name = key.name;
                }
            }
            None => ordered.push(key),
        }
    }
    ordered
}

/// `transformIndexConstraints` and `DefineIndex` compare the indexes required by the keys. Both PRIMARY KEY and UNIQUE own unique indexes.
pub(crate) fn same_index(left: &TableKeyConstraint, right: &TableKeyConstraint) -> bool {
    crate::catalog::work::inline(same_index_from(
        left,
        right,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("uncontrolled key comparison")
}

pub(crate) async fn same_index_from(
    left: &TableKeyConstraint,
    right: &TableKeyConstraint,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut impl crate::catalog::work::Work,
) -> Result<bool, crate::SQLError> {
    control.check()?;
    for (left, right) in [
        (&left.columns, &right.columns),
        (&left.included_columns, &right.included_columns),
    ] {
        if left.len() != right.len() {
            return Ok(false);
        }
        for (left, right) in left.iter().zip(right) {
            work.checkpoint().await?;
            control.check()?;
            if left.len() != right.len() {
                return Ok(false);
            }
            for (left, right) in left
                .as_bytes()
                .chunks(4096)
                .zip(right.as_bytes().chunks(4096))
            {
                work.checkpoint().await?;
                control.check()?;
                if left != right {
                    return Ok(false);
                }
            }
        }
    }
    Ok(left.nulls_not_distinct == right.nulls_not_distinct
        && left.without_overlaps == right.without_overlaps)
}

impl TableKeyConstraint {
    /// A new partition index and its owning constraint both receive local identities.
    pub(crate) fn for_partition(&self) -> Self {
        Self {
            name: None,
            catalog_identity: None,
            index_identity: None,
            partition_copy: true,
            ..self.clone()
        }
    }
}
