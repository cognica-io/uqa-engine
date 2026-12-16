//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog operator selection shares `PostgreSQL` function matching/ranking and owns only the requested operator's candidate types.

use super::super::{common::base_type, BuiltinFunctionOverload};
use super::{catalog, undefined_binary_operator};
use crate::{
    ast::{BinaryOp, ColumnType},
    SQLError,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

mod cache;
use cache::{retain_selection, selection_key, BuiltinSelections, SelectionTable};

/// Operator selection is a function of the operator name and its operand types without modifiers. Selections whose operands are builtin scalars or unknown, a bounded set, are made once per process; other operands are selected at every request.
static BUILTIN_SELECTIONS: BuiltinSelections = std::sync::RwLock::new(SelectionTable::new());

/// Remaining allowance that every builtin scalar selection stays below. With at least this much available, a fresh selection cannot exhaust the allowance, so a retained selection reports the same outcome; a smaller allowance selects afresh and keeps its quota errors independent of earlier selections.
const RETAINED_SELECTION_ALLOWANCE: usize = 1 << 20;

/// Selected declared operand types and result type for a binary SQL operator.
#[doc(hidden)]
pub fn binary_operator_types(
    op: BinaryOp,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
) -> Result<[ColumnType; 3], SQLError> {
    binary_operator_types_with_control(op, left, right, &ProductionControl::uncontrolled()).map(
        |types| {
            types
                .into_uncontrolled()
                .expect("ordinary operator types have no reservation")
        },
    )
}

/// Select the operand and result types for catalog operators and intrinsic embedding comparisons under the caller's allowance.
#[doc(hidden)]
pub fn binary_operator_types_with_control(
    op: BinaryOp,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Produced<[ColumnType; 3]>, SQLError> {
    control.check()?;
    if let Some(embedding) = super::embedding_operand(left, right) {
        if let Some([lhs, rhs]) = super::embedding_comparison_operands(op, left, right, embedding)?
        {
            return result(lhs, rhs, &ColumnType::Boolean, control);
        }
    }
    named_binary_operator_types_with_control(op.sql(), left, right, control)
}

pub(crate) fn named_binary_operator_types(
    name: &str,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
) -> Result<[ColumnType; 3], SQLError> {
    named_binary_operator_types_with_control(name, left, right, &ProductionControl::uncontrolled())
        .map(|types| {
            types
                .into_uncontrolled()
                .expect("ordinary operator types have no reservation")
        })
}

pub(crate) fn named_binary_operator_types_with_control(
    name: &str,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Produced<[ColumnType; 3]>, SQLError> {
    select_with_cache(name, left, right, control, &BUILTIN_SELECTIONS)
}

fn select_with_cache<const CAPACITY: usize>(
    name: &str,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
    control: &ProductionControl<'_>,
    cache: &BuiltinSelections<CAPACITY>,
) -> Result<Produced<[ColumnType; 3]>, SQLError> {
    control.check()?;
    let key = control
        .budget()
        .is_none_or(|budget| budget.available() >= RETAINED_SELECTION_ALLOWANCE)
        .then(|| selection_key(name, left, right))
        .flatten();
    let retained = key
        .as_ref()
        .and_then(|key| cache.read().ok().and_then(|selections| selections.get(key)));
    if let Some([left, right, output]) = retained {
        return result(left, right, output, control);
    }
    let selected = select_binary_operator_types(name, left, right, control)?;
    if let Some(key) = key {
        retain_selection(cache, key, &selected);
    }
    Ok(selected)
}

fn select_binary_operator_types(
    name: &str,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Produced<[ColumnType; 3]>, SQLError> {
    select_catalog_operator_types(name, left, right, None, control)
}

pub(super) fn select_catalog_operator_types(
    name: &str,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Produced<[ColumnType; 3]>, SQLError> {
    let arguments = normalized_arguments(left, right, control)?;
    // One unknown operand first tries the exact known base type, before preferred-type candidate selection.
    let exact_left = arguments[0].as_ref().or(arguments[1].as_ref());
    let exact_right = arguments[1].as_ref().or(arguments[0].as_ref());
    if let (Some(lhs), Some(rhs)) = (exact_left, exact_right) {
        for (_, left, right, output, _, _) in catalog::named(name) {
            control.check()?;
            if scalar_catalog_type(left) == Some(lhs) && scalar_catalog_type(right) == Some(rhs) {
                if let Some(output) = scalar_catalog_type(output) {
                    return result(lhs, rhs, output, control);
                }
            }
        }
    }
    let mut candidates = ProductionVec::new(*control);
    append_binary(&mut candidates, name, left, right, &[], catalog, control)?;
    let candidates = candidates.finish()?;
    if let (Some(lhs), Some(rhs)) = (exact_left, exact_right) {
        if let Some(candidate) = candidates.iter().find(|candidate| {
            matches!(candidate.argument_types.as_slice(), [left, right] if left == lhs && right == rhs)
        }) {
            return result(lhs, rhs, &candidate.return_type, control);
        }
    }
    let selected = super::super::overload_resolution::select_local_builtin_in_catalog(
        name,
        None,
        &[None, None],
        &*arguments,
        &candidates,
        catalog,
        control,
    )
    .map_err(|error| match error.sqlstate() {
        Some("53200" | "57014") => error,
        Some("42725") => super::super::ambiguous_binary_operator(left, name, right),
        _ => undefined_binary_operator(name, left, right),
    })?;
    result(
        &selected.builtin.argument_types[0],
        &selected.builtin.argument_types[1],
        &selected.builtin.return_type,
        control,
    )
}

fn normalized_arguments(
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Produced<[Option<ColumnType>; 2]>, SQLError> {
    let left = left
        .map(|ty| base_type(ty).without_type_modifiers_with_control(control))
        .transpose()?;
    let right = right
        .map(|ty| base_type(ty).without_type_modifiers_with_control(control))
        .transpose()?;
    let (left, left_memory) = left.map_or_else(
        || (None, control.empty_reservation()),
        |value| {
            let (value, memory) = value.into_parts();
            (Some(value), memory)
        },
    );
    let (right, right_memory) = right.map_or_else(
        || (None, control.empty_reservation()),
        |value| {
            let (value, memory) = value.into_parts();
            (Some(value), memory)
        },
    );
    control
        .finish([left, right], control.combine(left_memory, right_memory))
        .map_err(Into::into)
}

pub(super) fn append_binary(
    candidates: &mut ProductionVec<'_, BuiltinFunctionOverload>,
    name: &str,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
    local: &[crate::catalog::operators::declared::StoredOperator],
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    control.check()?;
    for (_, lhs, rhs, result, oid, _) in catalog::named(name) {
        if super::declared::shadowed(local, oid) {
            continue;
        }
        control.check()?;
        if let Some([left, right, result]) =
            declared_types([lhs, rhs, result], [left, right], catalog, control)?
        {
            candidates.push_produced(overload(name, [left, right], result, control)?)?;
        }
    }
    if let Some(shared) = shared_polymorphic_input(left, right, control)? {
        for (_, lhs, rhs, result, oid, _) in catalog::named(name) {
            if super::declared::shadowed(local, oid) {
                continue;
            }
            control.check()?;
            if let Some([left, right, result]) =
                shared_types([lhs, rhs, result], [left, right], shared, control)?
            {
                candidates.push_produced(overload(name, [left, right], result, control)?)?;
            }
        }
    }
    Ok(())
}

type ProducedTypes = [Produced<ColumnType>; 3];

fn declared_types(
    [lhs, rhs, result]: [&str; 3],
    inputs: [Option<&ColumnType>; 2],
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Option<ProducedTypes>, SQLError> {
    if let Some((range, multi)) = declared_pair(lhs, rhs, inputs) {
        let Some(family) = catalog
            .map(|catalog| catalog.value_range_type(range))
            .transpose()?
            .flatten()
        else {
            return Ok(None);
        };
        if family.multirange_oid != multi {
            return Ok(None);
        }
        return Ok(Some([
            base_type(inputs[0].expect("known range operand")).clone_with_control(control)?,
            base_type(inputs[1].expect("known range operand")).clone_with_control(control)?,
            catalog_type_with_control(result, control)?.expect("range predicate result"),
        ]));
    }
    if let Some([left, right]) = range_operands(lhs, rhs, inputs) {
        let result = catalog_type_with_control(result, control)?
            .expect("range containment has a concrete result");
        return Ok(Some([
            left.clone_with_control(control)?,
            right.clone_with_control(control)?,
            result,
        ]));
    }
    match (
        catalog_type_with_control(lhs, control)?,
        catalog_type_with_control(rhs, control)?,
        catalog_type_with_control(result, control)?,
    ) {
        (Some(lhs), Some(rhs), Some(result)) => Ok(Some([lhs, rhs, result])),
        _ => Ok(None),
    }
}

fn shared_types(
    [lhs, rhs, result]: [&str; 3],
    [left, right]: [Option<&ColumnType>; 2],
    (concrete, family): (&ColumnType, &str),
    control: &ProductionControl<'_>,
) -> Result<Option<ProducedTypes>, SQLError> {
    if lhs != family || rhs != family {
        return Ok(None);
    }
    let result = if result == family {
        concrete.clone_with_control(control)?
    } else {
        catalog_type_with_control(result, control)?.expect("concrete polymorphic operator result")
    };
    let operand = |ty: Option<&ColumnType>| match ty {
        Some(ty) => base_type(ty).without_type_modifiers_with_control(control),
        None => concrete.clone_with_control(control),
    };
    Ok(Some([operand(left)?, operand(right)?, result]))
}

impl super::BinaryOperatorCatalogEntry {
    /// Instantiate this exact declaration using the same operand rules as overload selection.
    pub(crate) fn types_for_inputs(
        self,
        inputs: [Option<&ColumnType>; 2],
        catalog: Option<&dyn crate::expr::SQLValueCatalog>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<[ColumnType; 3]>, SQLError> {
        control.check()?;
        let signature = [
            self.operand_types[0],
            self.operand_types[1],
            self.result_type,
        ];
        let types = match declared_types(signature, inputs, catalog, control)? {
            Some(types) => Some(types),
            None => match shared_polymorphic_input(inputs[0], inputs[1], control)? {
                Some(shared) => shared_types(signature, inputs, shared, control)?,
                None => None,
            },
        };
        let [left, right, output] =
            types.ok_or_else(|| undefined_binary_operator(self.name, inputs[0], inputs[1]))?;
        finish_types(left, right, output, control)
    }
}

/// Resolve a repeated polymorphic parameter to the single concrete type shared by both operands.
pub(super) fn shared_polymorphic_input<'a>(
    left: Option<&'a ColumnType>,
    right: Option<&'a ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Option<(&'a ColumnType, &'static str)>, SQLError> {
    let Some(concrete) = left.or(right).map(base_type) else {
        return Ok(None);
    };
    let Some(family) = crate::catalog::type_metadata::polymorphic_operator_input(concrete) else {
        return Ok(None);
    };
    // A domain can match a range or array through its base type. An enum domain has no anyenum operator.
    if matches!(
        family,
        ColumnType::Pseudo(crate::ast::ExpressionPseudoType::AnyEnum)
    ) && [left, right]
        .into_iter()
        .flatten()
        .any(|ty| matches!(ty, ColumnType::Domain { .. }))
    {
        return Ok(None);
    }
    if let Some((left, right)) = left.zip(right) {
        if !super::super::common::same_operator_type_with_control(left, right, control)? {
            return Ok(None);
        }
    }
    Ok(Some((
        concrete,
        crate::catalog::type_metadata::builtin_type_name(&family)
            .expect("polymorphic catalog type"),
    )))
}

/// Match both positions of an asymmetric signature. Only the catalog can
/// establish whether the two identities belong to a common declaration.
pub(super) fn declared_pair(
    left: &str,
    right: &str,
    inputs: [Option<&ColumnType>; 2],
) -> Option<(u32, u32)> {
    use crate::ast::ExpressionPseudoType as P;
    let (range, multi) = match (P::from_name(left)?, P::from_name(right)?) {
        (P::AnyRange, P::AnyMultiRange) => (inputs[0]?, inputs[1]?),
        (P::AnyMultiRange, P::AnyRange) => (inputs[1]?, inputs[0]?),
        _ => return None,
    };
    if let (ColumnType::DeclaredRange(range), ColumnType::DeclaredMultirange(multi)) =
        (base_type(range), base_type(multi))
    {
        Some((range.oid, multi.oid))
    } else {
        None
    }
}

pub(super) fn declared_range_input(left: Option<&ColumnType>, right: Option<&ColumnType>) -> bool {
    [left, right].into_iter().flatten().any(|ty| {
        matches!(
            base_type(ty),
            ColumnType::DeclaredRange(_) | ColumnType::DeclaredMultirange(_)
        )
    })
}

/// Instantiate asymmetric range signatures from one shared subtype; known operands must already agree with that subtype.
pub(super) fn range_operands(
    left: &str,
    right: &str,
    actual: [Option<&ColumnType>; 2],
) -> Option<[ColumnType; 2]> {
    use crate::ast::ExpressionPseudoType as P;
    if left == right {
        return None;
    }
    let left = P::from_name(left)?;
    let right = P::from_name(right)?;
    if ![left, right]
        .into_iter()
        .any(|ty| matches!(ty, P::AnyRange | P::AnyMultiRange))
    {
        return None;
    }
    let subtype = actual
        .into_iter()
        .flatten()
        .find_map(|ty| match base_type(ty) {
            ColumnType::Range(subtype) | ColumnType::Multirange(subtype) => Some(*subtype),
            _ => None,
        })?;
    let instantiate = |ty| match ty {
        P::AnyRange => Some(ColumnType::Range(subtype)),
        P::AnyMultiRange => Some(ColumnType::Multirange(subtype)),
        P::AnyElement => Some(subtype.scalar_type()),
        _ => None,
    };
    let expected = [instantiate(left)?, instantiate(right)?];
    actual
        .into_iter()
        .zip(&expected)
        .all(|(actual, expected)| {
            actual.is_none_or(|actual| {
                crate::catalog::type_metadata::pg_type_oid(base_type(actual))
                    == crate::catalog::type_metadata::pg_type_oid(expected)
            })
        })
        .then_some(expected)
}

pub(super) fn catalog_type(name: &str) -> Option<ColumnType> {
    catalog_type_with_control(name, &ProductionControl::uncontrolled())
        .expect("ordinary catalog type construction cannot be cancelled or limited")
        .map(|ty| {
            ty.into_uncontrolled()
                .expect("ordinary catalog type has no reservation")
        })
}

pub(super) fn catalog_type_with_control(
    name: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    if let Some(ty) = scalar_catalog_type(name) {
        return ty.clone_with_control(control).map(Some).map_err(Into::into);
    }
    match name {
        "_text" | "_aclitem" => {
            let element = if name == "_text" {
                ColumnType::Text
            } else {
                ColumnType::ACLItem
            };
            ColumnType::array_with_control(
                control.finish(element, control.empty_reservation())?,
                control,
            )
            .map(Some)
            .map_err(Into::into)
        }
        "anyarray" | "anyrange" | "anymultirange" | "anyenum" | "anyelement" => Ok(None),
        _ => match ColumnType::from_sql_name_with_control(name, control) {
            Ok(ty) => Ok(Some(ty)),
            Err(error) if matches!(error.sqlstate(), Some("53200" | "57014")) => Err(error),
            Err(_) => Ok(None),
        },
    }
}

fn scalar_catalog_type(name: &str) -> Option<&'static ColumnType> {
    // Polymorphic declarations are instantiated from their operands, not the catalog's pseudo type.
    if matches!(
        name,
        "anyarray" | "anyrange" | "anymultirange" | "anyenum" | "anyelement"
    ) {
        return None;
    }
    crate::catalog::type_metadata::builtin_scalar_type_by_name(name)
}

pub(super) fn overload<const N: usize>(
    name: &str,
    inputs: [Produced<ColumnType>; N],
    result: Produced<ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Produced<BuiltinFunctionOverload>, SQLError> {
    let name = control.copy_text(name)?;
    let mut names = ProductionVec::new(*control);
    names.reserve(N)?;
    for _ in 0..N {
        names.push_produced(control.finish(None, control.empty_reservation())?)?;
    }
    let names = names.finish()?;
    let mut types = ProductionVec::new(*control);
    types.reserve(N)?;
    for input in inputs {
        types.push_produced(input)?;
    }
    let types = types.finish()?;
    let (name, name_memory) = name.into_parts();
    let (argument_names, labels_memory) = names.into_parts();
    let (argument_types, types_memory) = types.into_parts();
    let (return_type, result_memory) = result.into_parts();
    control
        .finish(
            BuiltinFunctionOverload {
                oid: None,
                dispatch: None,
                variadic: false,
                name,
                argument_names,
                argument_types,
                default_arguments: 0,
                return_type,
            },
            control.combine(
                control.combine(name_memory, labels_memory),
                control.combine(types_memory, result_memory),
            ),
        )
        .map_err(Into::into)
}

fn result(
    left: &ColumnType,
    right: &ColumnType,
    result: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Produced<[ColumnType; 3]>, SQLError> {
    finish_types(
        left.clone_with_control(control)?,
        right.clone_with_control(control)?,
        result.clone_with_control(control)?,
        control,
    )
}

pub(super) fn finish_types(
    left: Produced<ColumnType>,
    right: Produced<ColumnType>,
    result: Produced<ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Produced<[ColumnType; 3]>, SQLError> {
    let (left, left_memory) = left.into_parts();
    let (right, right_memory) = right.into_parts();
    let (result, result_memory) = result.into_parts();
    control
        .finish(
            [left, right, result],
            control.combine(control.combine(left_memory, right_memory), result_memory),
        )
        .map_err(Into::into)
}

#[cfg(test)]
mod tests;
