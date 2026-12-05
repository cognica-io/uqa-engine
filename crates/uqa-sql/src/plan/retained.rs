//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared immutable CTE declarations retain the admission of their copied payloads.

use super::CTEPlan;
use crate::SQLError;
use std::sync::Arc;
use uqa_core::memory::{Produced, ProductionControl};

#[derive(Debug, Clone)]
pub struct RetainedCTEPlan(Arc<Produced<CTEPlan>>);

impl RetainedCTEPlan {
    pub fn capture(plan: &CTEPlan, control: &ProductionControl<'_>) -> Result<Self, SQLError> {
        Self::from_produced(plan.clone_with_control(control)?, control)
    }

    /// Retain an admitted declaration after preparation has attached shared analysis metadata. The Arc payload is admitted separately; reference-count bookkeeping follows the common shared-owner contract.
    pub fn from_produced(
        plan: Produced<CTEPlan>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let wrapper = control.reserve(size_of::<Produced<CTEPlan>>())?;
        let (plan, memory) = plan.into_parts();
        let output = control.finish(plan, control.combine(memory, wrapper))?;
        Ok(Self(Arc::new(output)))
    }
}

impl From<CTEPlan> for RetainedCTEPlan {
    fn from(plan: CTEPlan) -> Self {
        Self(Arc::new(
            ProductionControl::uncontrolled()
                .finish(plan, None)
                .expect("uncontrolled CTE ownership"),
        ))
    }
}

impl AsRef<CTEPlan> for RetainedCTEPlan {
    fn as_ref(&self) -> &CTEPlan {
        &self.0
    }
}

impl std::ops::Deref for RetainedCTEPlan {
    type Target = CTEPlan;
    fn deref(&self) -> &CTEPlan {
        self.as_ref()
    }
}
