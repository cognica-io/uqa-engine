//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A scalar range entry has one column and one value, including when the value is null.

use crate::{
    ast::FunctionBinding,
    catalog::builtin_routines::{
        bootstrap_candidates, bootstrap_routine_by_oid, BuiltinRoutineCatalogEntry,
    },
    routines::RoutineResolution,
    type_resolution::{BuiltinFunctionOverload, RoutineCallDescriptor},
    ColumnType, SQLError,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

impl FunctionBinding {
    /// A selected ordinary procedure supplies a single value to a range scan.
    pub fn scalar_source_entry(&self) -> Option<&'static BuiltinRoutineCatalogEntry> {
        let entry = bootstrap_routine_by_oid(self.builtin_oid?.get().into())?;
        scalar(entry).then_some(entry)
    }
}

fn scalar(entry: &BuiltinRoutineCatalogEntry) -> bool {
    entry.kind == "f"
        && !entry.returns_set()
        && entry.return_type != crate::catalog::type_metadata::pg_type_oid(&ColumnType::Record)
}

pub(super) fn select(
    routines: &dyn RoutineResolution,
    name: &str,
    call: RoutineCallDescriptor<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<FunctionBinding>>, SQLError> {
    let selected =
        if let Some(overload) = call.resolve_catalog_scalar(name, None, Some(routines), control)? {
            overload
        } else if let Some(fixed) = crate::type_resolution::resolve_fixed_builtin_call_with_control(
            name,
            None,
            call.argument_names,
            call.argument_types,
            call.explicit_variadic,
            Some(routines),
            control,
        )? {
            if let (Some(observer), [ty]) = (fixed.argument_observation, call.argument_types) {
                let (mut selected, memory) = fixed.selected.into_parts();
                let collation = FunctionBinding::selected_input_collation(Some(&selected.binding));
                selected.binding.dispatch = Some(observer.bind(ty.as_ref(), collation));
                control.finish(selected, memory)?
            } else {
                fixed.selected
            }
        } else {
            let mut candidates = ProductionVec::new(*control);
            for entry in bootstrap_candidates(name, None, control)? {
                if scalar(entry) {
                    if let Some(overload) = BuiltinFunctionOverload::from_catalog_entry(
                        entry,
                        call.argument_types.len(),
                        control,
                    )? {
                        candidates.push_produced(overload)?;
                    }
                }
            }
            if candidates.is_empty() {
                return Ok(None);
            }
            call.resolve_with_declarations(name, None, &candidates, Some(routines), control)?
        };
    let (mut binding, memory) = selected.binding.clone_with_control(control)?.into_parts();
    if let Some(entry) = binding.scalar_source_entry() {
        specialize(&mut binding, entry, name, call, routines, control)?;
    }
    Ok(Some(control.finish(binding, memory)?))
}

fn specialize(
    binding: &mut FunctionBinding,
    entry: &BuiltinRoutineCatalogEntry,
    name: &str,
    call: RoutineCallDescriptor<'_>,
    resolver: &dyn RoutineResolution,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    use crate::{
        ast::{EnumFunctionOperation, FunctionDispatch},
        type_resolution::{base_type, range_dispatch},
    };
    let inputs = call.argument_types;
    let mismatch = || {
        crate::type_resolution::function_resolution_error(
            "42883",
            name,
            call.argument_names,
            inputs,
            "does not exist",
        )
    };
    if let Some(operation) = crate::ast::RangeFunctionOperation::for_procedure(entry.oid) {
        use crate::ast::RangeFunctionOperation as Op;
        let [Some(left), Some(right)] = inputs else {
            return Err(mismatch());
        };
        let predicate = match operation {
            Op::ContainsElement => Op::Contains,
            Op::ElementContainedBy => Op::ContainedBy,
            op => op,
        };
        let selected = range_dispatch(predicate, left, Some(right), Some(resolver), control)?
            .ok_or_else(mismatch)?;
        binding.dispatch = Some(selected);
    } else if let Some(operation) = entry.range_operation() {
        // An unknown endpoint can inherit the other operand's range identity.
        let mut known = inputs.iter().flatten().map(base_type);
        let first = known
            .next()
            .ok_or_else(crate::type_resolution::polymorphic_unknown)?;
        let second = known.next();
        if second.is_some_and(|other| other != first) {
            return Err(mismatch());
        }
        binding.dispatch = Some(
            range_dispatch(operation, first, second, Some(resolver), control)?
                .ok_or_else(mismatch)?,
        );
    } else if let Some(operation) = EnumFunctionOperation::by_oid(entry.oid) {
        let reference = enum_reference(operation, inputs, control)?.ok_or_else(mismatch)?;
        binding.dispatch = Some(FunctionDispatch::Enum {
            operation,
            type_oid: reference.oid,
        });
    }
    Ok(())
}

pub(super) fn enum_reference<'a>(
    operation: crate::ast::EnumFunctionOperation,
    inputs: &'a [Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<Option<&'a crate::ast::EnumTypeReference>, SQLError> {
    let mut types = ProductionVec::new(*control);
    for arg in inputs {
        types.push_copy(arg.as_ref())?;
    }
    Ok(crate::type_resolution::enums::enum_argument_type(
        operation, &types,
    ))
}
