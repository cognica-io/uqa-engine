//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retrieval predicates and row functions within an active query statement.

mod functions;

use super::{
    binding::RetrievalBinding,
    driver::posting::posting_list_to_scored,
    runtime::{
        execute_preoptimized_scored_entries, execute_tree, expect_posting_output,
        TreeExecutionContext,
    },
};
use crate::query::block::context::RetrievalOutput;
use crate::query::graph_lifecycle::GraphLifecycle;
use uqa_core::ScoredEntry;
use uqa_operators::OperatorTree;
use uqa_sql::{SQLError, SQLParam, ScalarExpr};

use crate::catalog::index::physical::{EqualityProbe, EqualityTerms};

pub enum AcceleratedAccess {
    Tree(OperatorTree),
    Equality(EqualityProbe),
}

/// Planner-owned access selection and physical text limits.
pub trait RelationRetrievalPlanner: Sync {
    fn equality_probe(
        &self,
        table: &str,
        terms: EqualityTerms<'_>,
    ) -> Result<Option<EqualityProbe>, SQLError>;
    /// Costing and execution must select the same necessary equality before visiting individual posting lists.
    fn selected_equality(
        &self,
        table: &str,
        expression: &ScalarExpr,
        tree: &OperatorTree,
    ) -> Result<Option<EqualityProbe>, SQLError> {
        let terms = match tree {
            OperatorTree::Intersect(terms) => terms.as_slice(),
            OperatorTree::Filter { .. } => std::slice::from_ref(tree),
            _ => return Ok(None),
        };
        if !tree.is_membership_only() || uqa_sql::semantics::contains_retrieval(expression) {
            return Ok(None);
        }
        self.equality_probe(table, EqualityTerms::Native(terms))
    }

    fn accelerated_tree(
        &self,
        table: &str,
        expression: &ScalarExpr,
        tree: OperatorTree,
    ) -> Result<Option<OperatorTree>, SQLError>;
    fn text_top_k(
        &self,
        table: &str,
        tree: OperatorTree,
        top_k: usize,
    ) -> Result<OperatorTree, SQLError>;
}

/// Inputs for retrieval calls below the caller's statement and transaction boundary.
pub struct RetrievalQueryContext<'a> {
    pub binding: RetrievalBinding<'a>,
    pub trees: TreeExecutionContext<'a>,
    pub planner: &'a dyn RelationRetrievalPlanner,
    pub graphs: &'a dyn GraphLifecycle,
}
impl<'a> RetrievalQueryContext<'a> {
    /// Read relation declarations when lowering needs to distinguish stored pseudo columns or composite NULL tests from scalar storage predicates.
    fn lower_relation_where(
        &self,
        table: &str,
        expression: &ScalarExpr,
        params: &[SQLParam],
    ) -> Result<Option<OperatorTree>, SQLError> {
        let columns = if uqa_sql::retrieval::names_engine_pseudo_column(expression)
            || super::binding::has_column_null_test(expression)
        {
            self.trees
                .driver
                .relations
                .try_describe_query_table(table)
                .map_err(|error| {
                    SQLError::Internal(format!("resolve retrieval table `{table}`: {error}"))
                })?
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        self.binding
            .lower_relation_where(&columns, expression, params)
    }

    pub fn optimized(
        &self,
        table: &str,
        where_expr: Option<&ScalarExpr>,
        params: &[SQLParam],
        output: RetrievalOutput,
    ) -> Result<Option<Vec<ScoredEntry>>, SQLError> {
        let Some(expr) = where_expr else {
            return Ok(None);
        };
        let Some(tree) = self.lower_relation_where(table, expr, params)? else {
            return Ok(None);
        };
        let tree = tree_for_output(tree, output);
        let pl = expect_posting_output(
            execute_tree(&self.trees, table, table, params, &tree)?,
            "SQL WHERE",
        )?;
        Ok(Some(posting_list_to_scored(&pl)))
    }

    /// Lower and select an access tree without running its posting producers.
    pub fn plan_accelerated(
        &self,
        table: &str,
        where_expr: Option<&ScalarExpr>,
        params: &[SQLParam],
        output: RetrievalOutput,
    ) -> Result<Option<AcceleratedAccess>, SQLError> {
        let Some(expression) = where_expr else {
            return Ok(None);
        };
        if output != RetrievalOutput::Bitmap {
            use uqa_sql::{
                catalog::index::operator_classes::HashSupport, retrieval::RetrievalArguments,
            };
            if let Some((operator, field, key)) = HashSupport::bound_comparison(expression) {
                let value = self.binding.evaluate_argument(key, params)?;
                if matches!(value, uqa_core::Value::Null) {
                    return Ok(None);
                }
                let input = EqualityTerms::Bound {
                    operator,
                    field,
                    value: &value,
                };
                return Ok(self
                    .planner
                    .equality_probe(table, input)?
                    .map(AcceleratedAccess::Equality));
            }
        }
        let Some(tree) = self.lower_relation_where(table, expression, params)? else {
            return Ok(None);
        };
        let tree = tree_for_output(tree, output);
        if output != RetrievalOutput::Bitmap {
            if let Some(probe) = self.planner.selected_equality(table, expression, &tree)? {
                return Ok(Some(AcceleratedAccess::Equality(probe)));
            }
        }
        Ok(self
            .planner
            .accelerated_tree(table, expression, tree)?
            .map(AcceleratedAccess::Tree))
    }

    /// Defer execution of the exact tree selected by `plan_accelerated`.
    pub fn accelerated_entries<'b>(
        &self,
        table: &'b str,
        signal_table: &'b str,
        optimized: OperatorTree,
        params: &'b [SQLParam],
        output: RetrievalOutput,
    ) -> crate::query::scored_input::ScoredEntriesProducer<'b>
    where
        'a: 'b,
    {
        let trees = self.trees;
        Box::new(move || {
            execute_preoptimized_scored_entries(
                &trees,
                table,
                signal_table,
                params,
                &optimized,
                output,
            )
        })
    }

    /// Preserve the ordinary predicate's lowering and optimizer boundary while retaining complete text scores in bounded storage.
    pub fn captured(
        &self,
        table: &str,
        where_expr: Option<&ScalarExpr>,
        params: &[SQLParam],
        output: RetrievalOutput,
    ) -> Result<Option<crate::query::scored_input::ProducedScoredEntries>, SQLError> {
        let Some(expr) = where_expr else {
            return Ok(None);
        };
        let Some(tree) = self.lower_relation_where(table, expr, params)? else {
            return Ok(None);
        };
        let tree = tree_for_output(tree, output);
        super::runtime::execute_captured_tree(&self.trees, table, params, &tree).map(Some)
    }
}

fn tree_for_output(tree: OperatorTree, output: RetrievalOutput) -> OperatorTree {
    if output == RetrievalOutput::Membership {
        membership_tree(tree)
    } else {
        tree
    }
}

/// Set operations consume document identities. A threshold, fusion, ranked
/// leaf or explicit count keeps its score model and its validation.
fn membership_tree(tree: OperatorTree) -> OperatorTree {
    use uqa_operators::TextScoringMode;
    match tree {
        OperatorTree::BayesianScore {
            source,
            expected_relevant: None,
            ..
        } => *source,
        OperatorTree::Term {
            query,
            field,
            scoring: Some(TextScoringMode::BayesianBM25),
            top_k: None,
        } => OperatorTree::Term {
            query,
            field,
            scoring: Some(TextScoringMode::BM25),
            top_k: None,
        },
        OperatorTree::Intersect(children) => {
            OperatorTree::Intersect(children.into_iter().map(membership_tree).collect())
        }
        OperatorTree::Union(children) => {
            OperatorTree::Union(children.into_iter().map(membership_tree).collect())
        }
        OperatorTree::Complement(child) => {
            OperatorTree::Complement(Box::new(membership_tree(*child)))
        }
        other => other,
    }
}
