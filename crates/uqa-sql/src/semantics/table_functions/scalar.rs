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
    Ok(Some(selected.binding.clone_with_control(control)?))
}
