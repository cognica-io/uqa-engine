//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exact evidence fusion over repeatable ordered score inputs.

use std::iter::Peekable;
use uqa_core::{DocId, Payload, PostingEntry, PostingList, ScoredEntry};
use uqa_fusion::BayesianEvidenceFusion;
use uqa_scoring::EvidenceLogit;
use uqa_storage::StorageBackendError;

#[cfg(test)]
mod tests;

/// Keep input and consumer failures in the caller's error domain.
#[derive(Debug)]
pub enum EvidenceVisitError<E> {
    Input(E),
    Output(E),
    Fusion(StorageBackendError),
}

impl From<EvidenceVisitError<StorageBackendError>> for StorageBackendError {
    fn from(cause: EvidenceVisitError<StorageBackendError>) -> Self {
        match cause {
            EvidenceVisitError::Input(error)
            | EvidenceVisitError::Output(error)
            | EvidenceVisitError::Fusion(error) => error,
        }
    }
}

/// Materialize the coverage-adjusted signal rows required by batch fusers.
pub fn fusion_probability_matrix(postings: &[PostingList]) -> (Vec<DocId>, Vec<Vec<f64>>) {
    let mut ids = Vec::new();
    let mut rows = Vec::new();
    let Ok(()) = visit_covered_scores(postings, |id, scores| {
        ids.push(id);
        rows.push(scores.to_vec());
        Ok::<_, std::convert::Infallible>(())
    });
    (ids, rows)
}

/// Fuse each document immediately for models whose output is independent of other rows.
pub(crate) fn fuse_covered_scores<E>(
    postings: &[PostingList],
    mut fuse: impl FnMut(&[f64]) -> Result<f64, E>,
) -> Result<PostingList, E> {
    let mut entries = Vec::new();
    visit_covered_scores(postings, |doc_id, scores| {
        entries.push(PostingEntry::new(
            doc_id,
            Payload::with_score(fuse(scores)?),
        ));
        Ok::<_, E>(())
    })?;
    Ok(PostingList::from_sorted_unchecked(entries))
}

/// Visit calibrated inputs in document order. Coverage uses the size of the
/// union, so count the identities before substituting a score for each miss.
pub(crate) fn visit_covered_scores<E>(
    postings: &[PostingList],
    mut visit: impl FnMut(DocId, &[f64]) -> Result<(), E>,
) -> Result<(), E> {
    let mut total = 0;
    visit_sparse_scores(postings, |_, _| {
        total += 1;
        Ok::<_, E>(())
    })?;
    if total == 0 {
        return Ok(());
    }
    let defaults: Vec<_> = postings
        .iter()
        .map(|list| super::coverage_based_default(list.len(), total, 0.01))
        .collect();
    let mut scores = Vec::with_capacity(postings.len());
    visit_sparse_scores(postings, |id, probabilities| {
        scores.clear();
        scores.extend(
            probabilities
                .iter()
                .zip(&defaults)
                .map(|(p, default)| p.unwrap_or(*default)),
        );
        visit(id, &scores)
    })
}

/// Visit the scores present at every identity in the union of materialized signal lists.
pub(crate) fn visit_sparse_scores<E>(
    postings: &[PostingList],
    visit: impl FnMut(DocId, &[Option<f64>]) -> Result<(), E>,
) -> Result<(), E> {
    let replay = |signal: usize| {
        Ok::<_, E>(
            postings[signal]
                .iter()
                .map(|entry| Ok(ScoredEntry::from_entry(entry))),
        )
    };
    visit_ordered_union(postings.len(), replay, std::convert::identity, visit)
}

/// A complete lexical source observes zero BM25 on every absent row. Other
/// sparse inputs expose only the probability-like evidence they returned.
#[derive(Debug, Clone, Copy)]
pub enum EvidenceInput {
    Probability,
    Lexical(uqa_scoring::BayesianBM25Params),
    /// Signed prior-free log likelihood ratio. An omitted value is neutral.
    Logit,
    /// Raw lexical scores, with the fitted evidence at zero for a missing row.
    Calibrated(uqa_scoring::query_calibration::QueryCalibrationFit),
}

impl EvidenceInput {
    fn evidence(self, score: Option<f64>) -> Result<EvidenceLogit, StorageBackendError> {
        match self {
            Self::Probability => match score {
                Some(p) => EvidenceLogit::from_prior_free_probability(p),
                None => Ok(EvidenceLogit::neutral()),
            },
            Self::Logit => EvidenceLogit::new(score.unwrap_or(0.0)),
            Self::Calibrated(model) => {
                EvidenceLogit::new(score.map_or(model.e_null, |s| model.evidence(s)))
            }
            Self::Lexical(model) => {
                EvidenceLogit::new(model.alpha * (score.unwrap_or(0.0) - model.beta))
            }
        }
        .map_err(|error| StorageBackendError::Other(error.to_string()))
    }
}

/// Validate every probability before emitting output, then fuse the union in ascending identity order. Each replay must return the same ascending input; repeated identities retain their last score, as in the materialized score map. Memory is proportional to the number of signals, not their populations.
pub fn visit_exact_evidence<I, E>(
    fusion: &BayesianEvidenceFusion,
    signal_count: usize,
    replay: impl FnMut(usize) -> Result<I, E>,
    visit: impl FnMut(ScoredEntry) -> Result<(), E>,
) -> Result<(), EvidenceVisitError<E>>
where
    I: Iterator<Item = Result<ScoredEntry, E>>,
{
    visit_exact_inputs(
        fusion,
        signal_count,
        |_| EvidenceInput::Probability,
        replay,
        visit,
    )
}

/// Fuse already-bound score domains while preserving the ordered union and read-error precedence.
pub fn visit_exact_inputs<I, E>(
    fusion: &BayesianEvidenceFusion,
    signal_count: usize,
    domain: impl Fn(usize) -> EvidenceInput,
    replay: impl FnMut(usize) -> Result<I, E>,
    visit: impl FnMut(ScoredEntry) -> Result<(), E>,
) -> Result<(), EvidenceVisitError<E>>
where
    I: Iterator<Item = Result<ScoredEntry, E>>,
{
    visit_bound_inputs(
        signal_count,
        domain,
        replay,
        |evidence| {
            fusion
                .fuse(evidence)
                .map(uqa_scoring::PosteriorProbability::value)
                .map_err(|error| StorageBackendError::Other(error.to_string()))
        },
        visit,
    )
}

pub(super) fn visit_bound_inputs<I, E>(
    signal_count: usize,
    domain: impl Fn(usize) -> EvidenceInput,
    mut replay: impl FnMut(usize) -> Result<I, E>,
    fuse: impl Fn(&[EvidenceLogit]) -> Result<f64, StorageBackendError>,
    mut visit: impl FnMut(ScoredEntry) -> Result<(), E>,
) -> Result<(), EvidenceVisitError<E>>
where
    I: Iterator<Item = Result<ScoredEntry, E>>,
{
    for index in 0..signal_count {
        let source = domain(index);
        for entry in replay(index).map_err(EvidenceVisitError::Input)? {
            source
                .evidence(Some(entry.map_err(EvidenceVisitError::Input)?.score))
                .map_err(EvidenceVisitError::Fusion)?;
        }
    }
    let mut evidence = Vec::with_capacity(signal_count);
    visit_ordered_union(
        signal_count,
        replay,
        EvidenceVisitError::Input,
        |doc_id, scores| {
            evidence.clear();
            for (index, score) in scores.iter().enumerate() {
                evidence.push(
                    domain(index)
                        .evidence(*score)
                        .map_err(EvidenceVisitError::Fusion)?,
                );
            }
            let score = fuse(&evidence).map_err(EvidenceVisitError::Fusion)?;
            visit(ScoredEntry { doc_id, score }).map_err(EvidenceVisitError::Output)
        },
    )
}

pub(super) fn validate_probabilities<I, E>(
    signal_count: usize,
    replay: &mut impl FnMut(usize) -> Result<I, E>,
    operation: &str,
) -> Result<(), EvidenceVisitError<E>>
where
    I: Iterator<Item = Result<ScoredEntry, E>>,
{
    for signal in 0..signal_count {
        for entry in replay(signal).map_err(EvidenceVisitError::Input)? {
            let entry = entry.map_err(EvidenceVisitError::Input)?;
            crate::base::require_probability(entry.score, operation)
                .map_err(EvidenceVisitError::Fusion)?;
        }
    }
    Ok(())
}

pub(super) fn visit_ordered_union<I, E, V>(
    signal_count: usize,
    mut replay: impl FnMut(usize) -> Result<I, E>,
    input_error: impl Fn(E) -> V,
    mut visit: impl FnMut(DocId, &[Option<f64>]) -> Result<(), V>,
) -> Result<(), V>
where
    I: Iterator<Item = Result<ScoredEntry, E>>,
{
    let mut inputs = (0..signal_count)
        .map(|signal| replay(signal).map(Iterator::peekable).map_err(&input_error))
        .collect::<Result<Vec<_>, _>>()?;
    let mut probabilities = vec![None; signal_count];
    loop {
        let mut next: Option<DocId> = None;
        for input in &mut inputs {
            if let Some(id) = peek_identity(input).map_err(&input_error)? {
                next = Some(next.map_or(id, |old| old.min(id)));
            }
        }
        let Some(doc_id) = next else { return Ok(()) };
        for (input, probability) in inputs.iter_mut().zip(&mut probabilities) {
            *probability = None;
            while peek_identity(input).map_err(&input_error)? == Some(doc_id) {
                *probability = Some(
                    input
                        .next()
                        .expect("peeked score")
                        .map_err(&input_error)?
                        .score,
                );
            }
        }
        visit(doc_id, &probabilities)?;
    }
}

pub(super) fn peek_identity<I, E>(input: &mut Peekable<I>) -> Result<Option<DocId>, E>
where
    I: Iterator<Item = Result<ScoredEntry, E>>,
{
    match input.peek() {
        Some(Ok(entry)) => Ok(Some(entry.doc_id)),
        Some(Err(_)) => Err(input.next().expect("peeked input error").unwrap_err()),
        None => Ok(None),
    }
}
