//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL aggregate planning, bounded execution, and finalization.

use std::cmp::Ordering;
use std::sync::Arc;

use crate::{eval_scalar, ScalarEvalContext, ScalarExpr, ScalarOrder, SpillBuffer};
use uqa_core::{DecimalValue, Value};
use uqa_sql::catalog::aggregates::AggregateOperation;
use uqa_sql::expr::cast_value;
use uqa_sql::plan::QueryBlockPlan;
use uqa_sql::{SQLError, SQLParam};

use crate::functions::{SQLAggregateFactory, SQLAggregateState};

use crate::scalar::plan::{PlanSubqueryArena, QueryExpressionContext};
use uqa_sql::expr::core_value_to_json;

const AGGREGATE_MERGE_FAN_IN: usize = 16;

mod accumulator;
mod adaptive;
mod analysis;
pub(crate) mod array_inputs;
mod distinct;
mod executor;
mod finalize;
mod observation;
mod ordered_buffer;
mod ordering;
mod retained_size;
pub(crate) use retained_size::value_retained_bytes;
mod output;
mod partial_state;
mod projected;
mod projected_input;
mod registered_buffer;
mod rewrite;
mod sort_fallback;
pub(crate) mod state;
mod string_agg;
mod template;
mod transitions;
mod value_buffer;

pub use accumulator::*;
pub use analysis::*;
pub use distinct::*;
pub use executor::PhysicalAggregateExecutor;
pub use finalize::*;
pub use ordering::compare_extrema;
pub(crate) use output::outer::AggregateOuterRow;
pub use registered_buffer::*;
pub use rewrite::*;
pub use template::AggregateAccumulatorTemplate;
pub use value_buffer::*;

#[cfg(test)]
mod tests;
