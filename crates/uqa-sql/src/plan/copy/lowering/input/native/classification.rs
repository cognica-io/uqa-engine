//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The construction driver owns the unfinished query block while a caller-local
//! aggregate classifier selects its computation. Its catalog callbacks execute
//! on the caller's thread in the same order as the shared classifier's calls.

use super::{AggregateClassifier, Prefix, ProductionControl, QueryBlockPlan, Result, Work};
use crate::construction::Caller;

type Block = Prefix<Box<QueryBlockPlan>>;

#[derive(Clone, Copy)]
pub(super) enum AggregateInput<'a> {
    Shared(&'a (dyn AggregateClassifier + Sync)),
    Caller(&'a LocalClassification),
}

pub(super) type LocalClassification = Caller<Block>;

impl LocalClassification {
    pub(super) fn classify_pending(
        &self,
        aggregates: &dyn AggregateClassifier,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        self.service(|block| {
            block.compute = block.compute_kind_with_control(aggregates, control)?;
            Ok(())
        })
    }
}

impl AggregateInput<'_> {
    pub(super) async fn compute(
        self,
        mut block: Block,
        control: &ProductionControl<'_>,
        work: &mut Work<'_>,
    ) -> Result<Block> {
        match self {
            Self::Shared(aggregates) => {
                block.compute = block
                    .compute_with_work(control, work, &mut |expression| {
                        crate::semantics::aggregates::is_aggregate_with_control(
                            aggregates, expression, control,
                        )
                    })
                    .await?;
                Ok(block)
            }
            Self::Caller(local) => Ok(local.request(block, work).await),
        }
    }
}
