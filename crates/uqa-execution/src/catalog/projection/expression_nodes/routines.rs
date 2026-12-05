//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve retained routine identities through the existing SQL signature matcher.

use uqa_sql::{
    ast::FunctionBinding,
    catalog::{
        node_tree::expressions::{
            select_routine, ExpressionRoutines, RoutineDeclaration, RoutineIdentity,
        },
        type_metadata,
    },
    type_resolution::{
        resolve_fixed_builtin_call, ResolvedFunctionOverload, RoutineCallDescriptor,
    },
    SQLError,
};

use super::super::builtin_routines::{bootstrap_routines_named, BuiltinRoutineCatalogEntry};
use crate::catalog::context::CatalogContext;

pub(super) struct Routines<'a, 'b>(pub &'a CatalogContext<'b>);

impl ExpressionRoutines for Routines<'_, '_> {
    fn resolve(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        call: RoutineCallDescriptor<'_>,
    ) -> Result<RoutineIdentity, SQLError> {
        if let Some(selected) = resolve_fixed_builtin_call(
            name,
            binding,
            call.argument_names,
            call.argument_types,
            call.explicit_variadic,
            Some(self.0.routines),
        )? {
            return self.selected(selected.selected, call);
        }
        if let Some(selected) = self.0.routines.resolve_function_overload(
            name,
            binding,
            call.argument_names,
            call.argument_types,
            call.explicit_variadic,
        )? {
            return self.selected(selected, call);
        }
        let parts = uqa_sql::parse_regobject_name(name)
            .ok_or_else(|| SQLError::Internal(format!("invalid stored routine name {name}")))?;
        let (schema, local) = super::super::split_object_name(
            &parts,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )?;
        let mut declarations = Vec::new();
        for entry in bootstrap_routines_named(local) {
            let visible = super::super::routine_oid_for_arguments(
                self.0,
                schema,
                local,
                entry.argument_types,
            )?;
            if visible == Some(entry.oid) {
                declarations.push(self.declaration(entry)?);
            }
        }
        select_routine(name, &declarations, call)
    }
}

impl Routines<'_, '_> {
    fn declaration(
        &self,
        entry: &BuiltinRoutineCatalogEntry,
    ) -> Result<RoutineDeclaration, SQLError> {
        RoutineDeclaration::builtin(entry, |oid| {
            super::super::regtypes::resolve_catalog_user_type_by_oid(self.0, oid)
        })
    }

    fn selected(
        &self,
        selected: ResolvedFunctionOverload,
        call: RoutineCallDescriptor<'_>,
    ) -> Result<RoutineIdentity, SQLError> {
        if selected.binding.builtin {
            let names = uqa_sql::parse_regobject_name(&selected.binding.name)
                .ok_or_else(|| SQLError::Internal("invalid selected builtin name".into()))?;
            let local = names.last().expect("parsed routine name");
            let oids = selected
                .binding
                .argument_types
                .iter()
                .map(|name| type_metadata::routine_type_oid(name))
                .collect::<Vec<_>>();
            let entry = bootstrap_routines_named(local)
                .iter()
                .find(|entry| entry.argument_types == oids)
                .ok_or_else(|| {
                    SQLError::Internal(format!(
                        "selected builtin {} has no catalog signature",
                        selected.binding.name
                    ))
                })?;
            return select_routine(&selected.binding.name, &[self.declaration(entry)?], call);
        }
        let catalog = self.0.catalog_read_view();
        let functions =
            uqa_sql::routines::lifecycle::lookup::lookup_bound_sql_functions_by_binding(
                &catalog.snapshot().definitions.sql_user_functions,
                &selected.binding,
            )
            .ok_or_else(|| {
                SQLError::Internal("selected routine is absent from retained catalog".into())
            })?;
        let function = functions
            .iter()
            .find(|function| {
                uqa_sql::routines::routine_signature_types(&function.def)
                    == selected.binding.argument_types
            })
            .ok_or_else(|| {
                SQLError::Internal(
                    "selected routine signature is absent from retained catalog".into(),
                )
            })?;
        Ok(RoutineIdentity {
            oid: super::super::pg_proc::user_routine_catalog_oid(function)?,
            aggregate: None,
            returns_set: function.def.returns_set(),
            invocation: *selected.binding.invocation.ok_or_else(|| {
                SQLError::Internal("selected routine has no invocation binding".into())
            })?,
            result_type: selected.return_type,
        })
    }
}
