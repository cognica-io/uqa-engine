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
    extensions::{ExtensionTypeIdentity, ExtensionValue, StorageIdentity},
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
        let external = self.catalog.type_function(procedure, operation)?;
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

    pub fn receive(
        &self,
        reference: &BaseTypeReference,
        bytes: &[u8],
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>, SQLError> {
        control.check()?;
        let operation = TypeFunction::Receive;
        let runtime = self.selected(
            reference.object_id,
            reference.receive_procedure()?,
            operation,
        )?;
        let value = runtime
            .receive(self.request, bytes)
            .map_err(|error| error.into_sql(operation))?;
        uqa_sql::expr::datums::store_extension(reference, &value, control)
    }

    pub fn send(
        &self,
        reference: &BaseTypeReference,
        value: &ExtensionValue,
        output: &mut uqa_core::memory::ProductionVec<'_, u8>,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        let operation = TypeFunction::Send;
        let runtime = self.selected(reference.object_id, reference.send_procedure()?, operation)?;
        let bytes = runtime
            .send(self.request, value)
            .map_err(|error| error.into_sql(operation))?;
        output.extend_from_slice(&bytes)?;
        Ok(())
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

    /// Reconstitute a typed binding parameter in its original readable format.
    pub fn decode_extension(
        &self,
        identity: StorageIdentity,
        payload: &[u8],
        control: &ProductionControl<'_>,
    ) -> Result<ExtensionValue, SQLError> {
        let ty = self
            .catalog
            .extension_type_by_identity(self.database, identity.ty, control)?;
        let base = ty
            .definition
            .as_ref()
            .ok_or_else(uqa_sql::expr::missing_type_output)?;
        let operation = TypeFunction::Input;
        let runtime = self.selected(ty.object_id, base.metadata.io.input, operation)?;
        runtime
            .decode_payload(self.request, identity.format, payload)
            .map_err(|error| error.into_sql(operation))
    }

    pub fn output(
        &self,
        value: &ExtensionValue,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, SQLError> {
        let ty = self
            .catalog
            .extension_owner(self.database, value, control)?;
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
        Ok(control.finish(text.into_parts().0, None)?)
    }
}

impl CatalogReadView {
    fn type_function(
        &self,
        procedure: TypeProcedure,
        operation: TypeFunction,
    ) -> Result<&ExternalFunction, SQLError> {
        let invalid = || SQLError::Routine {
            sqlstate: "XX001".into(),
            message: format!("invalid type {} function identity", operation.label()),
        };
        let routine = self
            .sql_function_by_oid(procedure.oid)?
            .filter(|routine| routine.def.object_id == Some(procedure.object_id))
            .ok_or_else(invalid)?;
        let FunctionBody::External(external) = &routine.def.body else {
            return Err(invalid());
        };
        Ok(external)
    }

    pub(crate) fn type_function_export(
        &self,
        input: TypeProcedure,
    ) -> Result<uqa_sql::catalog::extensions::ResolvedTypeExport<'_>, SQLError> {
        let function = self.type_function(input, TypeFunction::Input)?;
        let (export, operation) = self
            .snapshot()
            .definitions
            .packages
            .selected_external(function)?;
        if operation != TypeFunction::Input {
            return Err(SQLError::Internal(
                "invalid base type input calling convention".into(),
            ));
        }
        Ok(export)
    }

    /// Resolve a payload by its non-reusable type incarnation, including
    /// database identity. SQL names can be reused after a drop.
    pub fn extension_owner(
        &self,
        database: DatabaseId,
        value: &ExtensionValue,
        control: &ProductionControl<'_>,
    ) -> Result<&uqa_sql::catalog::shell_type::StoredShellType, SQLError> {
        self.extension_type_by_identity(database, value.identity().ty, control)
    }

    fn extension_type_by_identity(
        &self,
        database: DatabaseId,
        identity: ExtensionTypeIdentity,
        control: &ProductionControl<'_>,
    ) -> Result<&uqa_sql::catalog::shell_type::StoredShellType, SQLError> {
        if identity.database() == database {
            for ty in self.shells() {
                control.check()?;
                if ty.object_id == identity.object() {
                    return Ok(ty);
                }
            }
        }
        Err(uqa_sql::expr::missing_type_output())
    }
}
