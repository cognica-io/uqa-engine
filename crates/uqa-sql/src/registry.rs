//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Function registry: maps SQL function names called inside `WHERE` /
//! projections to UQA-side semantics (text match, vector knn, hybrid
//! fusion, ...).
//!
//! The registry only **classifies** a function by name; the compiler
//! dispatches the actual operator construction once the call signature
//! is bound to its arguments.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionKind {
    /// `text_match(field, query_string)` - BM25 text retrieval.
    TextMatch,
    /// `field @@ query` - full-text query-string parser over text and
    /// vector signals.
    FTSMatch,
    /// `bayesian_match(field, query_string)` - Bayesian BM25 retrieval.
    BayesianMatch,
    /// `bayesian_match_with_prior(field, query, prior_field, mode)` -
    /// Bayesian BM25 adjusted by a document-level external prior.
    BayesianMatchWithPrior,
    /// `knn_match(field, query_vector, k)` - top-k cosine KNN.
    KNNMatch,
    /// `fuse_log_odds(signal_1, signal_2, ...)` - exact signed
    /// log-likelihood-ratio addition with one relevance prior.
    FuseLogOdds,
    /// `pool_positive_evidence(signal_1, signal_2, ...)` - gated,
    /// confidence-scaled retrieval pooling without a calibration theorem.
    PositiveEvidencePool,
    /// `fuse_bayesian_evidence(signal_1, signal_2, ...)` - exact signed
    /// log-likelihood-ratio addition with one relevance prior.
    BayesianEvidenceFusion,
    /// `graph_pagerank([graph_name])` - `PageRank` over a named graph.
    GraphPageRank,
    /// `graph_hits([graph_name])` - `HITS` over a named graph.
    GraphHITS,
    /// `graph_betweenness([graph_name])` - betweenness centrality over a
    /// named graph.
    GraphBetweenness,
    /// `graph_traverse(graph_name, start_vertex, label, max_hops)` -
    /// BFS traversal scoring.
    GraphTraverse,
    /// `graph_neighbors(graph_name, vertex_id, label, direction)` -
    /// 1-hop neighbor expansion.
    GraphNeighbors,
    /// `multi_field_match(field_1, query_1, field_2, query_2, ...)` -
    /// per-field Bayesian BM25 probabilities fused with log-odds conjunction.
    MultiFieldMatch,
    /// `staged_retrieval(field_1, query_1, top_k_1, field_2, query_2,
    /// top_k_2, ...)` - cascading BM25 `text_match`: each stage filters the
    /// candidate set from the previous stage and keeps top-k.
    StagedRetrieval,
    /// `deep_predict(model_name)` - runs the saved deep-fusion model.
    DeepPredict,
    /// `uqa_highlight(field, query [, start_tag, end_tag, max_fragments, fragment_size, analyzer])` - markup search results around matched terms.
    UQAHighlight,
    /// `uqa_facets(field [, field2, ...])` - facet counts over the
    /// posting list, computed against the current row context.
    UQAFacets,
    /// `traverse_match(graph, start, label, max_hops)` - BFS traversal
    /// emitting `(doc_id, score)` weighted by hop distance.
    TraverseMatch,
    /// `temporal_traverse(graph, start, label, max_hops, t_min, t_max)`
    /// - `traverse_match` filtered by edge `valid_from`/`valid_to`.
    TemporalTraverse,
    /// `rpq(expr, start [, graph])` - evaluate a Regular Path Query
    /// (Definition 5.1.2) and emit endpoint vertex ids reachable from
    /// `start` along paths matching `expr`.
    RPQ,
    /// `graph_create(graph_name)` - register a new in-memory graph.
    GraphCreate,
    /// `graph_drop(graph_name)` - drop a registered graph.
    GraphDrop,
    /// `graph_edges(graph_name [, label])` - emit every edge in the
    /// graph as `(source, target, label, weight)` rows.
    GraphEdges,
    /// `attention(signal_1, signal_2, ...)` - multi-signal attention
    /// fusion (single-head).
    AttentionFusion,
    /// `learned_fusion(model, signal_1, ...)` - learned per-feature
    /// weight fusion using a saved `LearnedFusion` model.
    LearnedFusion,
    /// `calibrated_vector_match(field, vector, k [, threshold])` -
    /// KNN with calibrated cosine probabilities (Paper 5).
    CalibratedVectorMatch,
    /// `sparse_threshold(signal, threshold)` - drop scores at or below
    /// the threshold and subtract it from survivors.
    SparseThreshold,
    /// `score_bm25([field,] query)` - projection helper exposing the
    /// current match score.
    ScoreBM25,
    /// `score_bayesian_bm25([field,] query)` - projection helper
    /// exposing the current Bayesian BM25 match score.
    ScoreBayesianBM25,
    /// `deep_learn(model, training_set)` - kick off analytical
    /// training (Paper 4) for the named deep-fusion model.
    DeepLearn,
    /// Deep-fusion construction helpers used inside `deep_learn` /
    /// `deep_predict` argument expressions:
    Convolve,
    Pool,
    Flatten,
    Dense,
    Softmax,
    Layer,
    Model,
}

impl FunctionKind {
    /// Posting-list operations available in a relation predicate.
    #[must_use]
    pub fn is_retrieval(self) -> bool {
        matches!(
            self,
            Self::TextMatch
                | Self::BayesianMatch
                | Self::FTSMatch
                | Self::BayesianMatchWithPrior
                | Self::CalibratedVectorMatch
                | Self::KNNMatch
                | Self::FuseLogOdds
                | Self::PositiveEvidencePool
                | Self::BayesianEvidenceFusion
                | Self::MultiFieldMatch
                | Self::StagedRetrieval
                | Self::AttentionFusion
                | Self::LearnedFusion
                | Self::SparseThreshold
                | Self::GraphPageRank
                | Self::GraphHITS
                | Self::GraphBetweenness
                | Self::GraphTraverse
                | Self::TraverseMatch
                | Self::GraphNeighbors
                | Self::GraphEdges
                | Self::TemporalTraverse
                | Self::RPQ
                | Self::DeepPredict
        )
    }
}

// A lexical table keeps lookup allocation free, including the first call.
const REGISTRY: &[(&str, FunctionKind)] = &[
    ("attention", FunctionKind::AttentionFusion),
    ("bayesian_match", FunctionKind::BayesianMatch),
    (
        "bayesian_match_with_prior",
        FunctionKind::BayesianMatchWithPrior,
    ),
    ("betweenness", FunctionKind::GraphBetweenness),
    (
        "calibrated_vector_match",
        FunctionKind::CalibratedVectorMatch,
    ),
    ("convolve", FunctionKind::Convolve),
    ("deep_learn", FunctionKind::DeepLearn),
    ("deep_predict", FunctionKind::DeepPredict),
    ("dense", FunctionKind::Dense),
    ("flatten", FunctionKind::Flatten),
    ("fts_match", FunctionKind::FTSMatch),
    ("fuse_attention", FunctionKind::AttentionFusion),
    (
        "fuse_bayesian_evidence",
        FunctionKind::BayesianEvidenceFusion,
    ),
    ("fuse_learned", FunctionKind::LearnedFusion),
    ("fuse_log_odds", FunctionKind::FuseLogOdds),
    ("fuse_multihead", FunctionKind::AttentionFusion),
    ("graph_betweenness", FunctionKind::GraphBetweenness),
    ("graph_create", FunctionKind::GraphCreate),
    ("graph_drop", FunctionKind::GraphDrop),
    ("graph_edges", FunctionKind::GraphEdges),
    ("graph_hits", FunctionKind::GraphHITS),
    ("graph_neighbors", FunctionKind::GraphNeighbors),
    ("graph_pagerank", FunctionKind::GraphPageRank),
    ("graph_traverse", FunctionKind::GraphTraverse),
    ("hits", FunctionKind::GraphHITS),
    ("knn_match", FunctionKind::KNNMatch),
    ("layer", FunctionKind::Layer),
    ("learned_fusion", FunctionKind::LearnedFusion),
    ("model", FunctionKind::Model),
    ("multi_field_match", FunctionKind::MultiFieldMatch),
    ("pagerank", FunctionKind::GraphPageRank),
    ("pool", FunctionKind::Pool),
    ("pool_positive_evidence", FunctionKind::PositiveEvidencePool),
    ("rpq", FunctionKind::RPQ),
    ("score_bayesian_bm25", FunctionKind::ScoreBayesianBM25),
    ("score_bm25", FunctionKind::ScoreBM25),
    ("softmax", FunctionKind::Softmax),
    ("sparse_threshold", FunctionKind::SparseThreshold),
    ("staged_retrieval", FunctionKind::StagedRetrieval),
    ("temporal_traverse", FunctionKind::TemporalTraverse),
    ("text_match", FunctionKind::TextMatch),
    ("traverse_match", FunctionKind::TraverseMatch),
    ("uqa_facets", FunctionKind::UQAFacets),
    ("uqa_highlight", FunctionKind::UQAHighlight),
];

pub fn lookup(name: &str) -> Option<FunctionKind> {
    REGISTRY
        .binary_search_by(|(registered, _)| {
            registered
                .bytes()
                .cmp(name.bytes().map(|byte| byte.to_ascii_lowercase()))
        })
        .ok()
        .map(|index| REGISTRY[index].1)
}

/// Typed match syntax remains a text predicate when operand resolution
/// selects neither a catalog operator nor a user-defined implementation.
/// A selected routine or `JSONPath` operator has its own binding.
fn bound_operator(binding: &crate::ast::FunctionBinding) -> Option<FunctionKind> {
    match binding.scalar_operator()? {
        crate::catalog::operators::ScalarOperator::Match => Some(FunctionKind::FTSMatch),
        _ => None,
    }
}

/// A selected routine owns the call, including when its spelling coincides with a search operator.
#[must_use]
pub fn operator_kind(
    name: &str,
    binding: Option<&crate::ast::FunctionBinding>,
) -> Option<FunctionKind> {
    if let Some(binding) = binding {
        return bound_operator(binding);
    }
    lookup(&crate::semantics::builtin_function_dispatch_name(name))
}

pub(crate) fn unbound_operator_with_control(
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<FunctionKind>, crate::SQLError> {
    let local = crate::semantics::builtin_function_dispatch_name_with_control(name, control)?;
    Ok(lookup(&local))
}

/// Decide whether arguments are field identifiers before observing their types. Visible routine candidates need the ordinary SQL types for overload selection.
pub(crate) fn field_operator(
    args: &[crate::ScalarExpr],
    ordered_count: usize,
    input: &crate::RowSchema,
    routines: &dyn crate::routines::RoutineResolution,
    name: &str,
    binding: Option<&crate::ast::FunctionBinding>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<FunctionKind>, crate::SQLError> {
    if let Some(binding) = binding {
        return Ok(bound_operator(binding));
    }
    let Some(kind) = unbound_operator_with_control(name, control)? else {
        return Ok(None);
    };
    if routines.has_untyped_function_with_control(name, control)? {
        return Ok(None);
    }
    // A pseudo-field has no column type to observe. A real column with the
    // same name remains eligible for ordinary SQL overload resolution.
    let count = args.len() + ordered_count;
    if routines.has_visible_function_arity_with_control(name, count, control)?
        && !args.first().is_some_and(|arg| {
            matches!(arg, crate::ScalarExpr::Column(name) if !input.has_unqualified_column(name))
                && crate::semantics::text_indexes::is_all_fields_reference(arg)
        })
    {
        return Ok(None);
    }
    Ok(Some(kind))
}

/// Resolve a call left to the operator registry. A selected SQL routine already owns its dispatch, even if it shares a registry name.
#[must_use]
pub fn operator_call(expr: &crate::ScalarExpr) -> Option<FunctionKind> {
    let crate::ScalarExpr::Func { name, binding, .. } = expr else {
        return None;
    };
    operator_kind(name, binding.as_ref())
}

pub fn is_registered(name: &str) -> bool {
    lookup(name).is_some()
}

/// Whether a row-producing operator function owns an explicit relation
/// argument. These functions are compiled specially so their first SQL
/// argument is a relation identifier rather than a scalar value.
pub fn is_operator_join_table_function(name: &str) -> bool {
    if name.contains('.') {
        return false;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "text_similarity_join"
            | "vector_similarity_join"
            | "graph_join"
            | "hybrid_join"
            | "cross_paradigm_join"
    )
}

/// Sorted list of registered SQL function names. CLI completion and
/// documentation generators should consume this instead of duplicating
/// function names.
pub fn registered_names() -> Vec<&'static str> {
    registered_names_iter().collect()
}

/// Borrow registered names in the same lexical order without constructing a name buffer.
pub fn registered_names_iter() -> impl ExactSizeIterator<Item = &'static str> {
    REGISTRY.iter().map(|&(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_strictly_ordered_and_every_name_resolves() {
        assert!(REGISTRY.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for &(name, kind) in REGISTRY {
            assert_eq!(lookup(name), Some(kind));
            assert_eq!(lookup(&name.to_ascii_uppercase()), Some(kind));
        }
    }

    #[test]
    fn known_names_resolve() {
        assert_eq!(lookup("text_match"), Some(FunctionKind::TextMatch));
        assert_eq!(lookup("KNN_MATCH"), Some(FunctionKind::KNNMatch));
        assert_eq!(lookup("fuse_log_odds"), Some(FunctionKind::FuseLogOdds));
        assert_eq!(
            lookup("pool_positive_evidence"),
            Some(FunctionKind::PositiveEvidencePool)
        );
        assert_eq!(
            lookup("fuse_bayesian_evidence"),
            Some(FunctionKind::BayesianEvidenceFusion)
        );
        assert!(registered_names().contains(&"deep_predict"));
    }

    #[test]
    fn unknown_returns_none() {
        assert_eq!(lookup("does_not_exist"), None);
    }

    #[test]
    fn operator_join_table_functions_are_classified_separately() {
        assert!(is_operator_join_table_function("vector_similarity_join"));
        assert!(is_operator_join_table_function("GRAPH_JOIN"));
        assert!(!is_operator_join_table_function(
            "app.vector_similarity_join"
        ));
        assert!(!is_operator_join_table_function("knn_match"));
    }
}
