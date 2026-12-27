//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The construction driver owns the unfinished query block while a caller-local
//! aggregate classifier selects its computation. Its catalog callbacks execute
//! on the caller's thread in the same order as the shared classifier's calls.

use super::{AggregateClassifier, Prefix, ProductionControl, QueryBlockPlan, Result, Work};
use std::sync::Mutex;

type Block = Prefix<Box<QueryBlockPlan>>;

#[derive(Clone, Copy)]
pub(super) enum AggregateInput<'a> {
    Shared(&'a (dyn AggregateClassifier + Sync)),
    Caller(&'a LocalClassification),
}

#[derive(Default)]
pub(super) struct LocalClassification(Mutex<Exchange>);

#[derive(Default)]
enum Exchange {
    #[default]
    Empty,
    Requested(Block),
    Classified(Block),
}

impl LocalClassification {
    pub(super) fn classify_pending(
        &self,
        aggregates: &dyn AggregateClassifier,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        let mut exchange = self.0.lock().expect("private aggregate classification");
        if let Exchange::Requested(mut block) = exchange.take_request() {
            drop(exchange);
            block.compute = block.compute_kind_with_control(aggregates, control)?;
            *self.0.lock().expect("private aggregate classification") = Exchange::Classified(block);
        }
        Ok(())
    }
}

impl Exchange {
    fn take_request(&mut self) -> Self {
        if matches!(self, Self::Requested(_)) {
            std::mem::take(self)
        } else {
            Self::Empty
        }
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
            Self::Caller(local) => {
                *local.0.lock().expect("private aggregate classification") =
                    Exchange::Requested(block);
                work.checkpoint().await;
                let result =
                    std::mem::take(&mut *local.0.lock().expect("private aggregate classification"));
                let Exchange::Classified(block) = result else {
                    unreachable!("query resumes after its block has been classified")
                };
                Ok(block)
            }
        }
    }
}
