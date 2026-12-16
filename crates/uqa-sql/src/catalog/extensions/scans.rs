//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A stored binding retains both the catalog address and the incarnation.
//! The instance name is display syntax after selection.
use std::num::NonZeroU32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BoundModelScan {
    pub oid: NonZeroU32,
    pub object_id: [u8; 16],
    pub schema_generation: [u8; 16],
    pub operation: NonZeroU32,
}

use super::{procedures, MODEL_SCHEMA};
use crate::{
    ast::{FunctionBinding, FunctionValueBinding},
    routines::RoutineResolution,
    ColumnType, SQLError, ScalarExpr,
};
use uqa_core::{
    memory::{Produced, ProductionControl},
    RelationName, Value,
};

const SCAN: &str = "scan";

pub enum ScanRequest<'a> {
    Select {
        instance: &'a Value,
        operation: &'a Value,
    },
    Bound(BoundModelScan),
}

pub struct ModelSignature {
    pub target: BoundModelScan,
    /// Selector types followed by the operation's data arguments.
    pub parameters: Produced<Vec<ColumnType>>,
    pub columns: Produced<Vec<String>>,
    pub types: Produced<Vec<ColumnType>>,
}

fn invalid_call() -> SQLError {
    SQLError::Routine {
        sqlstate: "42883".into(),
        message: format!("invalid arguments for {MODEL_SCHEMA}.{SCAN}"),
    }
}

impl ModelSignature {
    pub const SELECTORS: [ColumnType; 2] = [ColumnType::Text, ColumnType::Text];

    pub(crate) fn selected(name: &str, binding: Option<&FunctionBinding>) -> bool {
        match binding {
            Some(binding) => binding.model_scan().is_some(),
            None => procedures::local_name(name) == Some(RelationName::decoded(SCAN)),
        }
    }

    pub(crate) fn resolve(
        routines: &dyn RoutineResolution,
        name: &str,
        binding: Option<&FunctionBinding>,
        args: &[ScalarExpr],
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, SQLError> {
        let result = if let Some(binding) = binding {
            let Some(bound) = binding.model_scan() else {
                return Ok(None);
            };
            routines.model_signature(ScanRequest::Bound(bound), control)?
        } else {
            if !Self::selected(name, None) {
                return Ok(None);
            }
            let [instance, operation, ..] = args else {
                return Err(invalid_call());
            };
            let read = |expr: &ScalarExpr| {
                crate::type_resolution::constant_value(expr, control)?.ok_or_else(|| {
                    SQLError::Routine {
                        sqlstate: "42P18".into(),
                        message: "model scan selectors must be known when binding the query".into(),
                    }
                })
            };
            let instance = read(instance)?;
            let operation = read(operation)?;
            routines.model_signature(
                ScanRequest::Select {
                    instance: &instance,
                    operation: &operation,
                },
                control,
            )?
        };
        if result.parameters.len() != args.len() {
            return Err(invalid_call());
        }
        for arg in args {
            let input = crate::ir::scalar_call_argument(arg)?;
            if input.name.is_some() || input.explicit_variadic {
                return Err(invalid_call());
            }
        }
        Ok(Some(result))
    }

    pub(crate) fn bind(
        &self,
        name: &str,
        types: &[Option<ColumnType>],
        control: &ProductionControl<'_>,
    ) -> Result<Produced<FunctionBinding>, SQLError> {
        if types.len() != self.parameters.len()
            || types
                .iter()
                .zip(self.parameters.iter())
                .any(|(source, target)| {
                    source
                        .as_ref()
                        .is_some_and(|ty| !procedures::accepts_type(ty, target))
                })
        {
            return Err(invalid_call());
        }
        let (mut binding, memory) =
            FunctionBinding::builtin_by_name_with_control(name, None, control)?.into_parts();
        let value = control.reserve(size_of::<FunctionValueBinding>())?;
        binding.value_binding = Some(Box::new(FunctionValueBinding::ModelScan(self.target)));
        Ok(control.finish(binding, control.combine(memory, value))?)
    }
}
