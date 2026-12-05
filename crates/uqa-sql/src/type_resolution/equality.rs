//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` equality-operator operand binding.

use crate::ast::{ColumnType, ColumnTypeInputWork};
use crate::catalog::{
    index::operator_classes::{default_btree_operator_class, BuiltinBTreeOperatorClass},
    type_metadata,
    work::{inline, ReferenceWork},
};
use crate::SQLError;
use uqa_core::memory::{Produced, ProductionControl};

use super::{
    common::{
        base_type, base_type_with_work, common_type_with_control, same_operator_type_with_work,
    },
    operators::equality_operator_available_with_work,
    overload_resolution::{canonical_column_type_name_with_work, implicit_cast_with_work},
};

pub fn equality_operand_type(
    left: &ColumnType,
    right: &ColumnType,
) -> Result<ColumnType, SQLError> {
    equality_operand_type_with_control(left, right, &ProductionControl::uncontrolled()).map(|ty| {
        ty.into_uncontrolled()
            .expect("ordinary equality type has no reservation")
    })
}

/// Preserve the existing equality coercion rules while retaining any copied type payload under the caller's allowance.
pub fn equality_operand_type_with_control(
    left: &ColumnType,
    right: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Produced<ColumnType>, SQLError> {
    inline(equality_with_work(
        left,
        right,
        control,
        &mut ReferenceWork {
            control,
            work: &mut (),
        },
    ))?
    .ok_or_else(|| undefined_equality_operator(left, right))
}

async fn equality_with_work<W: ColumnTypeInputWork<Error = SQLError>>(
    left: &ColumnType,
    right: &ColumnType,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    control.check()?;
    if !equality_operator_available_with_work(left, control, work).await?
        || !equality_operator_available_with_work(right, control, work).await?
    {
        return Ok(None);
    }
    if matches!(left, ColumnType::Array(_)) || matches!(right, ColumnType::Array(_)) {
        if same_operator_type_with_work(left, right, control, work).await? {
            return left.clone_with_input_work(control, work).await.map(Some);
        }
        return Ok(None);
    }
    if left.is_character_string() && right.is_character_string() {
        // Two columns represented by strings can have their own equality operator. A binary-compatible declaration such as varchar uses the input of its class.
        let left_class = default_btree_operator_class(left);
        if let Some(class) =
            left_class.filter(|class| Some(*class) == default_btree_operator_class(right))
        {
            if let Some(input) = type_metadata::builtin_scalar_type(class.input_type_oid) {
                return input.clone_with_input_work(control, work).await.map(Some);
            }
        }
        let operands = match super::operators::binary_operator_types_with_control(
            crate::ast::BinaryOp::Equal,
            Some(left),
            Some(right),
            control,
        ) {
            Ok(operands) => operands,
            Err(error) if error.sqlstate() == Some("42883") => return Ok(None),
            Err(error) => return Err(error),
        };
        if operands[0] == operands[1] {
            return operands[0]
                .clone_with_input_work(control, work)
                .await
                .map(Some);
        }
        // The name/text cross-type operators compare both complete strings without narrowing the text to name.
        return Ok(Some(
            control.finish(ColumnType::Text, control.empty_reservation())?,
        ));
    }
    match common_type_with_control(left, right, control) {
        Ok(value) => Ok(Some(value)),
        Err(error) if matches!(error.sqlstate(), Some("53200" | "57014")) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Resolve the comparison type accepted by a `PostgreSQL` foreign key. The referenced key's operator class makes compatibility directional: an implicit cast from the referencing type to the referenced type is valid, while the reverse cast alone is not. Integer widths, floating widths, character strings, and date/timestamp types additionally have cross-type equality operators in their shared operator families.
pub fn foreign_key_operand_type(
    referencing: &ColumnType,
    referenced: &ColumnType,
) -> Result<ColumnType, SQLError> {
    foreign_key_operand_type_with_control(
        referencing,
        referenced,
        &ProductionControl::uncontrolled(),
    )
    .map(|ty| {
        ty.into_uncontrolled()
            .expect("ordinary foreign key type has no reservation")
    })
}

/// Retain comparison types and canonical type names under the caller's allowance while applying the ordinary foreign-key coercion rules.
pub fn foreign_key_operand_type_with_control(
    referencing: &ColumnType,
    referenced: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Produced<ColumnType>, SQLError> {
    matching_foreign_key_operand_type(referencing, referenced, ForeignKeyUse::Definition, control)?
        .ok_or_else(|| undefined_equality_operator(base_type(referencing), base_type(referenced)))
}

/// Stored references can predate operator-family admission. A new declaration always binds against the current index family.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForeignKeyUse {
    Definition,
    Stored,
}

/// A missing operator is a type mismatch. Errors from binding and admitting its operands propagate separately.
pub(crate) fn matching_foreign_key_operand_type(
    referencing: &ColumnType,
    referenced: &ColumnType,
    usage: ForeignKeyUse,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    inline(foreign_key_operand_type_with_work(
        referencing,
        referenced,
        usage,
        control,
        &mut ReferenceWork {
            control,
            work: &mut (),
        },
    ))
}

pub(crate) async fn foreign_key_operand_type_with_work<W: ColumnTypeInputWork<Error = SQLError>>(
    referencing: &ColumnType,
    referenced: &ColumnType,
    usage: ForeignKeyUse,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    Ok(
        bind_foreign_key(referencing, referenced, usage, control, work)
            .await?
            .map(|binding| binding.comparison),
    )
}

/// The three operator identities recorded in each position of a foreign key's catalog tuple.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ForeignKeyOperators {
    pub parent_child: u32,
    pub parent_parent: u32,
    pub child_child: u32,
}

struct BoundForeignKey {
    comparison: Produced<ColumnType>,
    family: Option<(&'static BuiltinBTreeOperatorClass, u32)>,
}

/// Project the operators used to enforce a stored reference. Engine-specific types without a `PostgreSQL` operator family have no catalog operator identity.
pub fn stored_foreign_key_operators(
    referencing: &ColumnType,
    referenced: &ColumnType,
    period_column: bool,
) -> Result<Option<ForeignKeyOperators>, SQLError> {
    use crate::catalog::{
        access_methods::GIST,
        index::{
            operator_classes::builtin_operator_classes,
            operator_families::{
                search_operator, BTREE_EQUAL_STRATEGY, GIST_RANGE_OVERLAP_STRATEGY,
            },
        },
    };
    let control = ProductionControl::uncontrolled();
    let binding = inline(bind_foreign_key(
        referencing,
        referenced,
        ForeignKeyUse::Stored,
        &control,
        &mut ReferenceWork {
            control: &control,
            work: &mut (),
        },
    ))?
    .ok_or_else(|| undefined_equality_operator(referenced, referencing))?;
    let Some((class, child)) = binding.family else {
        return Ok(None);
    };
    let parent = class.input_type_oid;
    let (family, strategy) = if period_column {
        let gist = builtin_operator_classes()
            .find(|item| item.default && item.method == GIST.oid.0 && item.input == parent)
            .ok_or_else(|| {
                SQLError::Internal("PERIOD foreign key lacks a range operator class".into())
            })?;
        (gist.family, GIST_RANGE_OVERLAP_STRATEGY)
    } else {
        (class.family_oid, BTREE_EQUAL_STRATEGY)
    };
    let operator = |left, right| {
        search_operator(family, left, right, strategy).ok_or_else(|| {
            SQLError::Internal(format!(
                "operator family {family} lacks strategy {strategy} for {left} and {right}"
            ))
        })
    };
    let parent_parent = operator(parent, parent)?;
    let (parent_child, child_child) = if parent == child {
        (parent_parent, parent_parent)
    } else {
        (operator(parent, child)?, operator(child, child)?)
    };
    Ok(Some(ForeignKeyOperators {
        parent_child,
        parent_parent,
        child_child,
    }))
}

async fn bind_foreign_key<W: ColumnTypeInputWork<Error = SQLError>>(
    referencing: &ColumnType,
    referenced: &ColumnType,
    usage: ForeignKeyUse,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<Option<BoundForeignKey>, SQLError> {
    control.check()?;
    let referencing = base_type_with_work(referencing, control, work).await?;
    let referenced = base_type_with_work(referenced, control, work).await?;
    if let Some(binding) = bind_foreign_key_family(referencing, referenced, control, work).await? {
        return Ok(Some(binding));
    }
    // Earlier catalog declarations allowed pairs of character-string types and compared both values as blank-padded character or text. Their column types are the complete stored binding for these pairs.
    if usage == ForeignKeyUse::Stored
        && referencing.is_character_string()
        && referenced.is_character_string()
    {
        let comparison = if matches!(referencing, ColumnType::Bpchar | ColumnType::Character(_))
            || matches!(referenced, ColumnType::Bpchar | ColumnType::Character(_))
        {
            ColumnType::Bpchar
        } else {
            ColumnType::Text
        };
        let family =
            default_btree_operator_class(&comparison).map(|class| (class, class.input_type_oid));
        return Ok(Some(BoundForeignKey {
            comparison: control.finish(comparison, control.empty_reservation())?,
            family,
        }));
    }
    Ok(None)
}

async fn bind_foreign_key_family<W: ColumnTypeInputWork<Error = SQLError>>(
    referencing: &ColumnType,
    referenced: &ColumnType,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<Option<BoundForeignKey>, SQLError> {
    let parent_class = default_btree_operator_class(referenced);
    let scalar_class = parent_class
        .filter(|class| {
            type_metadata::routine_pseudo_type_name(i64::from(class.input_type_oid)).is_none()
        })
        .and_then(|class| {
            type_metadata::builtin_scalar_type(class.input_type_oid).map(|input| (class, input))
        });
    if let Some((class, input)) = scalar_class {
        let input_oid = class.input_type_oid;
        let (element, dimensions) = referencing.array_shape_with_work(control, work).await?;
        if matches!(element, ColumnType::Named(_)) {
            return Ok(None);
        }
        let oid = if dimensions == 0 {
            type_metadata::pg_type_oid(element)
        } else {
            type_metadata::pg_type_array_oid(element)
        };
        let fk_oid = u32::try_from(oid).map_err(|_| {
            SQLError::Internal("foreign-key operand OID outside the catalog range".into())
        })?;
        if fk_oid != input_oid
            && class.equality_operator(input_oid, fk_oid).is_some()
            && class.equality_operator(fk_oid, fk_oid).is_some()
        {
            return Ok(equality_with_work(referencing, input, control, work)
                .await?
                .map(|comparison| BoundForeignKey {
                    comparison,
                    family: Some((class, fk_oid)),
                }));
        }
        if fk_oid == input_oid
            || super::cast_catalog_entry_with_control(referencing, input, control)?
                .is_some_and(|cast| cast.context == b'i')
        {
            return Ok(Some(BoundForeignKey {
                comparison: input.clone_with_input_work(control, work).await?,
                family: Some((class, input_oid)),
            }));
        }
        return Ok(None);
    }
    // Polymorphic classes retain the actual array, record, range or enum identity. Extension types can supply equality without a PostgreSQL class OID.
    let Some(comparison) = equality_with_work(referencing, referenced, control, work).await? else {
        return Ok(None);
    };
    let referencing_name = canonical_column_type_name_with_work(referencing, control, work).await?;
    let referenced_name = canonical_column_type_name_with_work(referenced, control, work).await?;
    if implicit_cast_with_work(&referencing_name, &referenced_name, control, work).await? {
        return Ok(Some(BoundForeignKey {
            comparison,
            family: parent_class.map(|class| (class, class.input_type_oid)),
        }));
    }
    ColumnType::retire_with_work(comparison, control, work).await?;
    Ok(None)
}

fn undefined_equality_operator(left: &ColumnType, right: &ColumnType) -> SQLError {
    super::undefined_binary_operator(Some(left), "=", Some(right))
}
