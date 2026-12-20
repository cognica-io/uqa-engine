//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve a catalog range family from the selected input, keeping domains on element arguments.
use super::{
    ColumnType, FunctionBinding, FunctionDispatch, FunctionTypeResolver, Produced,
    ProductionControl, RangeFunctionOperation as Op, SQLError,
};
use crate::catalog::type_metadata::pg_type_oid;

fn declared_oid(ty: &ColumnType) -> Option<u32> {
    match super::super::base_type(ty) {
        ColumnType::DeclaredRange(r) | ColumnType::DeclaredMultirange(r) => Some(r.oid),
        _ => None,
    }
}

pub(super) fn selection(
    operation: Op,
    left: &ColumnType,
    right: Option<&ColumnType>,
    resolver: Option<&dyn FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<Option<FunctionDispatch>, SQLError> {
    let (primary, other) = if operation == Op::ContainedBy {
        (right.unwrap_or(left), right.map(|_| left))
    } else {
        (left, right)
    };
    let Some(type_oid) = declared_oid(primary) else {
        return Ok(None);
    };
    let bound = |operation, type_oid| {
        Some(FunctionDispatch::DeclaredRange {
            operation,
            type_oid,
        })
    };
    let Some(other) = other else {
        return Ok(bound(operation, type_oid));
    };
    control.check()?;
    if declared_oid(other) == Some(type_oid) {
        return Ok(bound(operation, type_oid));
    }
    let Some(family) = resolver
        .and_then(|r| r.composite_types())
        .map(|catalog| catalog.range_descriptor(type_oid))
        .transpose()?
        .flatten()
    else {
        return Ok(None);
    };
    if let Some(oid) = declared_oid(other) {
        if oid == family.range_oid || oid == family.multirange_oid {
            return Ok(bound(
                operation,
                if operation == Op::ContainedBy {
                    oid
                } else {
                    type_oid
                },
            ));
        }
    }
    if pg_type_oid(other) != pg_type_oid(&family.endpoint) {
        return Ok(None);
    }
    Ok(match operation {
        Op::Contains => bound(Op::ContainsElement, type_oid),
        Op::ContainedBy => bound(Op::ElementContainedBy, type_oid),
        _ => None,
    })
}

pub(in crate::type_resolution) fn declared_result(
    name: &str,
    binding: Option<&FunctionBinding>,
    arguments: &[Option<ColumnType>],
    resolver: Option<&dyn FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let (operation, type_oid) = if let Some(binding) = binding {
        let Some(FunctionDispatch::DeclaredRange {
            operation,
            type_oid,
        }) = binding.dispatch
        else {
            return Ok(None);
        };
        (operation, type_oid)
    } else {
        let Some(type_oid) = arguments
            .first()
            .and_then(Option::as_ref)
            .and_then(declared_oid)
        else {
            return Ok(None);
        };
        let Some(operation) = super::function_operation(name) else {
            return Ok(None);
        };
        (operation, type_oid)
    };
    let primary = usize::from(operation == Op::ElementContainedBy);
    if let Some(Some(first)) = arguments.get(primary) {
        if !operation.accepts_input(first, arguments.len()) {
            return Ok(None);
        }
    }
    match operation {
        Op::Lower | Op::Upper => {
            let family = resolver
                .and_then(|r| r.composite_types())
                .map(|view| view.range_descriptor(type_oid))
                .transpose()?
                .flatten();
            family
                .map(|family| {
                    family
                        .endpoint
                        .clone_with_control(control)
                        .map_err(Into::into)
                })
                .transpose()
        }
        Op::Merge | Op::Multirange => {
            let Some(catalog) = resolver.and_then(|r| r.enum_labels()) else {
                return Ok(None);
            };
            let Some(family) = catalog.value_range_type(type_oid)? else {
                return Ok(None);
            };
            match (operation, arguments) {
                (Op::Merge, [_]) if type_oid == family.multirange_oid => family
                    .range_type_with_control(Some(catalog), control)
                    .map(Some),
                (Op::Merge, [_, other])
                    if type_oid == family.range_oid
                        && other
                            .as_ref()
                            .is_none_or(|ty| declared_oid(ty) == Some(type_oid)) =>
                {
                    family
                        .range_type_with_control(Some(catalog), control)
                        .map(Some)
                }
                (Op::Multirange, [_]) if type_oid == family.range_oid => {
                    catalog.value_type_by_oid_with_control(family.multirange_oid, control)
                }
                _ => Ok(None),
            }
        }
        _ => Ok(Some(
            control.finish(ColumnType::Boolean, control.empty_reservation())?,
        )),
    }
}
