//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A stored binding retains both the catalog address and the incarnation.
//! The instance name is display syntax after selection.
use super::models::SelectedModelAccess;
use std::num::NonZeroU32;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BoundModelScan {
    pub oid: NonZeroU32,
    pub object_id: [u8; 16],
    pub schema_generation: [u8; 16],
    pub operation: NonZeroU32,
}

/// The nondominated physical alternatives of one call, retained across
/// join enumeration. All copies share a single planning lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoice {
    alternatives: Arc<Produced<Vec<SelectedModelAccess>>>,
    selected: usize,
}

impl ModelChoice {
    pub fn new(
        alternatives: Produced<Vec<SelectedModelAccess>>,
        selected: usize,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        if selected >= alternatives.len() {
            return Err(SQLError::Internal(
                "missing model access alternative".into(),
            ));
        }
        Ok(Self {
            alternatives: alternatives.into_shared(control)?,
            selected,
        })
    }
    pub fn alternatives(&self) -> &[SelectedModelAccess] {
        &self.alternatives
    }
    pub fn index(&self) -> usize {
        self.selected
    }
    pub fn choose(&self, selected: usize) -> Result<Self, SQLError> {
        if selected >= self.alternatives.len() {
            return Err(SQLError::Internal(
                "invalid model access alternative".into(),
            ));
        }
        Ok(Self {
            alternatives: Arc::clone(&self.alternatives),
            selected,
        })
    }
}
impl std::ops::Deref for ModelChoice {
    type Target = SelectedModelAccess;
    fn deref(&self) -> &Self::Target {
        &self.alternatives[self.selected]
    }
}
impl uqa_core::memory::ObserveAllocations for ModelChoice {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.alternatives)
    }
}

/// Persist only the logical address. Each new planning pass derives its
/// physical choice from the statement's own snapshot and parameters.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct ModelScanBinding {
    pub target: BoundModelScan,
    #[serde(skip)]
    pub access: Option<ModelChoice>,
}
impl From<BoundModelScan> for ModelScanBinding {
    fn from(target: BoundModelScan) -> Self {
        Self {
            target,
            access: None,
        }
    }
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
        binding.value_binding = Some(Box::new(FunctionValueBinding::ModelScan(
            self.target.into(),
        )));
        Ok(control.finish(binding, control.combine(memory, value))?)
    }
}
