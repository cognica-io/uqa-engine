//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind C declarations to immutable host exports. Restoring an existing
//! declaration checks its captured identity without selecting another symbol.

use super::{ExtensionRegistry, TypeExportKey};
use std::num::NonZeroU32;
use uqa_sql::{
    ast::{BoundTypeFunction, ExternalFunction},
    catalog::extensions::{ResolvedTypeExport, TypeFunction},
    SQLError,
};

impl ExtensionRegistry {
    pub(crate) fn bind_external(&self, function: &mut ExternalFunction) -> Result<(), SQLError> {
        let module = &function.module;
        if self.artifact(module).is_none() {
            return Err(SQLError::Routine {
                sqlstate: "58P01".into(),
                message: format!("could not access file \"{module}\": No such file or directory"),
            });
        }
        let (export, operation) =
            self.type_symbol(module, &function.symbol)
                .ok_or_else(|| SQLError::Routine {
                    sqlstate: "42883".into(),
                    message: format!(
                        "could not find function \"{}\" in file \"{module}\"",
                        function.symbol
                    ),
                })?;
        function.binding = Some(BoundTypeFunction {
            contract: export.extension.package().contract(),
            export: export.descriptor.id.0.get(),
            operation,
        });
        Ok(())
    }

    pub(crate) fn external_operation(
        &self,
        function: &ExternalFunction,
    ) -> Result<(TypeExportKey, TypeFunction), SQLError> {
        let binding = function
            .binding
            .as_ref()
            .ok_or_else(|| invalid_identity(function))?;
        let key = NonZeroU32::new(binding.export).ok_or_else(|| invalid_identity(function))?;
        Ok((TypeExportKey(key), binding.operation))
    }

    pub(crate) fn selected_external(
        &self,
        function: &ExternalFunction,
    ) -> Result<(ResolvedTypeExport<'_>, TypeFunction), SQLError> {
        let invalid = || invalid_identity(function);
        let binding = function.binding.as_ref().ok_or_else(invalid)?;
        let (key, operation) = self.external_operation(function)?;
        let selected = self
            .type_export(&function.module, key)
            .ok_or_else(invalid)?;
        if selected.extension.package().contract() != binding.contract
            || !selected
                .descriptor
                .io
                .symbols()
                .any(|(name, operation)| operation == binding.operation && name == function.symbol)
        {
            return Err(invalid());
        }
        Ok((selected, operation))
    }
}

fn invalid_identity(function: &ExternalFunction) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX001".into(),
        message: format!(
            "invalid external function identity in module \"{}\"",
            function.module
        ),
    }
}
