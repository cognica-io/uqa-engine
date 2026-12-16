//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve an admitted base type against the SQL statement's catalog generation.
//! The routine OID and non-reused object identity were captured at completion.

use super::{ExtensionRegistry, TypeError, TypeRequest, TypeRuntime};
use crate::catalog::CatalogReadView;
use uqa_core::{
    catalog_identity::DatabaseId,
    extensions::{ExtensionTypeIdentity, ExtensionValue},
    memory::{Produced, ProductionControl},
    Value,
};
use uqa_sql::{
    ast::{BaseTypeReference, ExternalFunction, FunctionBody},
    catalog::{base_type::TypeProcedure, extensions::TypeFunction},
    SQLError,
};

impl ExtensionRegistry {
    pub(crate) fn bound_type_runtime(
        &self,
        function: &ExternalFunction,
        database: DatabaseId,
        object: [u8; 16],
        operation: TypeFunction,
    ) -> Result<TypeRuntime<'_>, SQLError> {
        let (export, selected) = Self::external_operation(function)?;
        if operation != selected {
            return Err(SQLError::Internal(
                "type function has a different calling convention".into(),
            ));
        }
        let identity = ExtensionTypeIdentity::new(database, object)
            .map_err(|error| TypeError::from(error).into_sql(operation))?;
        self.type_runtime(&function.module, export, identity)
            .map_err(|error| SQLError::Routine {
                sqlstate: "58P01".into(),
                message: error.to_string(),
            })
    }
}

pub struct TypeIOContext<'a> {
    pub catalog: &'a CatalogReadView,
    pub database: DatabaseId,
    pub request: TypeRequest<'a>,
}

impl TypeIOContext<'_> {
    fn selected(
        &self,
        object: [u8; 16],
        procedure: TypeProcedure,
        operation: TypeFunction,
    ) -> Result<TypeRuntime<'_>, SQLError> {
        let invalid = || SQLError::Routine {
            sqlstate: "XX001".into(),
            message: format!("invalid type {} function identity", operation.label()),
        };
        let routine = self
            .catalog
            .sql_function_by_oid(procedure.oid)?
            .filter(|routine| routine.def.object_id == Some(procedure.object_id))
            .ok_or_else(invalid)?;
        let FunctionBody::External(external) = &routine.def.body else {
            return Err(invalid());
        };
        self.catalog
            .snapshot()
            .definitions
            .packages
            .bound_type_runtime(external, self.database, object, operation)
    }

    pub fn input(
        &self,
        reference: &BaseTypeReference,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>, SQLError> {
        control.check()?;
        let operation = TypeFunction::Input;
        let runtime = self.selected(reference.object_id, reference.metadata.io.input, operation)?;
        let value = runtime
            .input(self.request, text)
            .map_err(|error| error.into_sql(operation))?;
        uqa_sql::expr::datums::store_extension(reference, &value, control)
    }

    pub fn read_tuple(
        &self,
        reference: &BaseTypeReference,
        bytes: &[u8],
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>, SQLError> {
        control.check()?;
        let operation = TypeFunction::Output;
        let runtime =
            self.selected(reference.object_id, reference.metadata.io.output, operation)?;
        let value = runtime
            .read_tuple(self.request, bytes)
            .map_err(|error| error.into_sql(operation))?;
        // The immutable frame owns its original admission until its last reference drops.
        Ok(control.finish(Value::Extension(value), control.empty_reservation())?)
    }

    pub fn admit_payload(
        &self,
        reference: &BaseTypeReference,
        bytes: &[u8],
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>, SQLError> {
        control.check()?;
        let operation = TypeFunction::Input;
        let runtime = self.selected(reference.object_id, reference.metadata.io.input, operation)?;
        let value = runtime
            .admit_payload(self.request, bytes)
            .map_err(|error| error.into_sql(operation))?;
        uqa_sql::expr::datums::store_extension(reference, &value, control)
    }

    pub fn output(
        &self,
        value: &ExtensionValue,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, SQLError> {
        let identity = value.identity().ty;
        for ty in self.catalog.shells() {
            control.check()?;
            if ty.object_id != identity.object() {
                continue;
            }
            let base = ty
                .definition
                .as_ref()
                .ok_or_else(uqa_sql::expr::missing_type_output)?;
            let operation = TypeFunction::Output;
            let runtime = self.selected(ty.object_id, base.metadata.io.output, operation)?;
            let text = runtime
                .output(self.request, value)
                .map_err(|error| error.into_sql(operation))?;
            // Callback allocations belong to the bounded child. Transfer ordinary
            // output directly or admit the destination in the caller's owner.
            if control.budget().is_some() {
                return Ok(control.copy_text(&text)?);
            }
            return Ok(control.finish(text.into_parts().0, None)?);
        }
        Err(uqa_sql::expr::missing_type_output())
    }
}
