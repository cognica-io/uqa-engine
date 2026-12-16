//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Pin the installed type for each declared result export. A package can
//! produce a domain payload without knowing a database or catalog object ID.
use super::{Action, ModelControl, ModelError, ModelHost, ModelResult, OperationEffect};
use crate::catalog::extensions::runtime::{ExtensionRegistry, TypeRequest};
use std::num::NonZeroU32;
use uqa_core::{extensions::ExtensionTypeIdentity, memory::Produced, Value};
use uqa_sql::{
    catalog::extensions::{models::FieldDomain, TypeExportKey},
    SQLError,
};

pub struct ModelOutputType {
    pub(crate) registry: ExtensionRegistry,
    pub(crate) package: Produced<String>,
    pub(crate) key: TypeExportKey,
    pub(crate) identity: ExtensionTypeIdentity,
}

impl ModelControl {
    pub(super) fn bind_outputs(
        &mut self,
        action: Action<'_>,
        host: &impl ModelHost,
    ) -> Result<(), SQLError> {
        let operation = match action {
            Action::Apply { operation } | Action::Scan { operation, .. } => operation,
            Action::Create | Action::Migrate { .. } => return Ok(()),
        };
        let fields = match &operation.effect {
            OperationEffect::Command { result } => std::slice::from_ref(result),
            OperationEffect::Scan { columns, .. } => columns.as_slice(),
        };
        for field in fields {
            self.check()?;
            if let FieldDomain::Export(key) = field.domain {
                if !self.outputs.iter().any(|binding| binding.key == key) {
                    if let Some(binding) = host.output_type(key, self)? {
                        self.outputs.push(binding)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Admit an encoded payload in a declared, readable format. The bound
    /// codec validates bytes before they can enter a model row or result.
    pub fn output_value(
        &self,
        key: TypeExportKey,
        format: NonZeroU32,
        bytes: &[u8],
    ) -> ModelResult<Value> {
        self.check()?;
        let binding = self
            .outputs
            .iter()
            .find(|binding| binding.key == key)
            .ok_or(ModelError::Protocol("undeclared model result type"))?;
        let runtime = binding
            .registry
            .type_runtime(&binding.package, key, binding.identity)
            .map_err(|_| ModelError::Protocol("missing model result type"))?;
        let request = TypeRequest {
            memory: self.memory(),
            cancellation: &self.cancellation,
            typmod: None,
        };
        Ok(Value::Extension(
            runtime.decode_payload(request, format, bytes)?,
        ))
    }
}
