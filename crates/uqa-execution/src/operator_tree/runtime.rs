//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retrieval-tree optimization, active-statement checks and physical execution.

use super::driver::{context::PhysicalDriverContext, PhysicalRetrievalDriver};
use super::{OperatorOutput, PlanExecutor};
use uqa_core::PostingList;
use uqa_operators::{OperatorTree, TextScoringMode};
use uqa_sql::{SQLError, SQLParam};

type DriverResult<T> = Result<T, SQLError>;

pub trait RetrievalPlanOptimizer: Sync {
    fn optimize(&self, table: &str, tree: &OperatorTree) -> DriverResult<OperatorTree>;
}

pub trait RetrievalTransactionState: Sync {
    fn transaction_depth(&self) -> usize;

    /// Calibration reads one consistent population, supplied by a live transaction or a retained statement view.
    fn has_statement_read_view(&self) -> bool {
        self.transaction_depth() != 0
    }
}

#[derive(Clone, Copy)]
pub struct TreeExecutionContext<'a> {
    pub driver: PhysicalDriverContext<'a>,
    pub tables: &'a dyn crate::query::table_read::QueryTableAccess,
    pub optimizer: &'a dyn RetrievalPlanOptimizer,
    pub transaction: &'a dyn RetrievalTransactionState,
}

impl TreeExecutionContext<'_> {
    fn physical_driver<'a>(
        &'a self,
        table: &'a str,
        signal_table: &'a str,
        params: &'a [SQLParam],
        tree: &OperatorTree,
    ) -> DriverResult<PhysicalRetrievalDriver<'a>> {
        validate_text_top_k_placement(tree)?;
        if !self.transaction.has_statement_read_view() && tree_requires_calibration_snapshot(tree) {
            return Err(SQLError::Internal(
                "calibrating operator execution requires a statement read view".into(),
            ));
        }
        Ok(PhysicalRetrievalDriver::new(
            self.driver,
            table,
            signal_table,
            params,
        ))
    }
}

/// Execute below an existing statement read boundary.
pub fn execute_tree(
    context: &TreeExecutionContext<'_>,
    table: &str,
    signal_table: &str,
    params: &[SQLParam],
    tree: &OperatorTree,
) -> DriverResult<OperatorOutput> {
    optimize_and_execute_tree(context, table, signal_table, params, tree)
}

pub fn optimize_and_execute_tree(
    context: &TreeExecutionContext<'_>,
    table: &str,
    signal_table: &str,
    params: &[SQLParam],
    tree: &OperatorTree,
) -> DriverResult<OperatorOutput> {
    validate_text_top_k_placement(tree)?;
    let optimized = context.optimizer.optimize(table, tree)?;
    execute_physical_tree(context, table, signal_table, params, &optimized)
}

pub fn execute_preoptimized_tree(
    context: &TreeExecutionContext<'_>,
    table: &str,
    signal_table: &str,
    params: &[SQLParam],
    tree: &OperatorTree,
) -> DriverResult<OperatorOutput> {
    execute_physical_tree(context, table, signal_table, params, tree)
}

/// Optimize a relation-local tree at its ordinary active-statement boundary and capture eligible complete text scores before row delivery.
pub(super) fn execute_captured_tree(
    context: &TreeExecutionContext<'_>,
    table: &str,
    params: &[SQLParam],
    tree: &OperatorTree,
) -> DriverResult<crate::query::scored_input::ProducedScoredEntries> {
    validate_text_top_k_placement(tree)?;
    let optimized = context.optimizer.optimize(table, tree)?;
    capture_scored_entries(context, table, table, params, &optimized, true)
}

/// Consume complete retrieval into its bounded SQL input owner when its score-only tree has direct cursors.
pub(super) fn execute_preoptimized_scored_entries(
    context: &TreeExecutionContext<'_>,
    table: &str,
    signal_table: &str,
    params: &[SQLParam],
    tree: &OperatorTree,
    capture_complete_scores: bool,
) -> DriverResult<crate::query::scored_input::ProducedScoredEntries> {
    capture_scored_entries(
        context,
        table,
        signal_table,
        params,
        tree,
        capture_complete_scores,
    )
}

fn capture_scored_entries(
    context: &TreeExecutionContext<'_>,
    table: &str,
    signal_table: &str,
    params: &[SQLParam],
    tree: &OperatorTree,
    capture_complete_scores: bool,
) -> DriverResult<crate::query::scored_input::ProducedScoredEntries> {
    let driver = context.physical_driver(table, signal_table, params, tree)?;
    if capture_complete_scores {
        if let Some(entries) = driver.capture_scored_input(tree)? {
            // Access paths for a deferred filter become known only after capture.
            let statistics = match &entries.access {
                crate::cumulative::access::ScanSource::Direct => {
                    crate::cumulative::access::RelationScan::default()
                }
                source => context
                    .tables
                    .scan_statistics(context.tables.table(table)?.as_ref(), source.clone())?,
            };
            return Ok(crate::query::scored_input::ProducedScoredEntries::Captured(
                Box::new(entries),
                statistics,
            ));
        }
    }
    let output = PlanExecutor::new(&driver).execute(tree)?;
    let posting = expect_posting_output(output, "SQL WHERE")?;
    Ok(super::driver::posting::posting_list_to_scored(&posting).into())
}

fn execute_physical_tree(
    context: &TreeExecutionContext<'_>,
    table: &str,
    signal_table: &str,
    params: &[SQLParam],
    tree: &OperatorTree,
) -> DriverResult<OperatorOutput> {
    let driver = context.physical_driver(table, signal_table, params, tree)?;
    let mut executor = PlanExecutor::new(&driver);
    executor.execute(tree)
}

fn validate_text_top_k_placement(tree: &OperatorTree) -> DriverResult<()> {
    let root_is_physical_text = matches!(tree, OperatorTree::Term { top_k: Some(_), .. });
    let mut physical_text_nodes = 0_usize;
    tree.visit(&mut |node| {
        if matches!(node, OperatorTree::Term { top_k: Some(_), .. }) {
            physical_text_nodes += 1;
        }
    });
    if physical_text_nodes == usize::from(root_is_physical_text) {
        Ok(())
    } else {
        Err(SQLError::Internal(
            "physical text top-k is valid only as the root retrieval leaf".into(),
        ))
    }
}

pub fn tree_requires_calibration_snapshot(tree: &OperatorTree) -> bool {
    let mut requires_snapshot = false;
    tree.visit(&mut |node| {
        requires_snapshot |= matches!(
            node,
            OperatorTree::BayesianScore { .. }
                | OperatorTree::Term {
                    scoring: Some(
                        TextScoringMode::BayesianBM25 | TextScoringMode::BayesianBM25WithCount(_)
                    ),
                    ..
                }
                | OperatorTree::Phrase {
                    scoring: Some(
                        TextScoringMode::BayesianBM25 | TextScoringMode::BayesianBM25WithCount(_)
                    ),
                    ..
                }
                | OperatorTree::BayesianMatchWithPrior { .. }
                | OperatorTree::MultiFieldSearch { .. }
        );
    });
    requires_snapshot
}

pub fn expect_posting_output(output: OperatorOutput, context: &str) -> DriverResult<PostingList> {
    match output {
        OperatorOutput::Posting(result) => Ok(result),
        OperatorOutput::Graph(result) => Ok(result.to_posting_list()),
        OperatorOutput::Generalized(_) => Err(SQLError::TypeMismatch(format!(
            "{context} requires single-document rows, but the physical plan produced join tuples"
        ))),
    }
}

#[cfg(test)]
mod tests;
