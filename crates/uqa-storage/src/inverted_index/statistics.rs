//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Query statistics retain analyzer output, encoded terms and provider reads under one allowance.

use super::InvertedIndex;
use crate::{
    read_control::StorageReadControl, StorageBackendError, StorageBackendResult, TokenTermKey,
};
use uqa_analysis::{AnalysisError, AnalyzedText, TokenTerm};
use uqa_core::memory::{Budgeted, BudgetedString, BudgetedVec};

pub(crate) fn field_name(
    field: &str,
    control: &StorageReadControl,
) -> StorageBackendResult<BudgetedString> {
    control.check()?;
    let mut output = BudgetedString::new(control.memory());
    output.reserve(field.len())?;
    for (offset, character) in field.chars().enumerate() {
        if offset % 1024 == 0 {
            control.check()?;
        }
        output.push(character)?;
    }
    control.check()?;
    Ok(output)
}

fn analysis_error(error: AnalysisError, control: &StorageReadControl) -> StorageBackendError {
    match error {
        AnalysisError::Memory(error) => StorageBackendError::Memory(error),
        AnalysisError::Cancelled => control.check().err().unwrap_or_else(|| {
            StorageBackendError::Cancelled(uqa_core::QueryCancelled::USER_REQUEST)
        }),
        error => StorageBackendError::Analysis(error),
    }
}

fn query_tokens(
    index: &dyn InvertedIndex,
    field: &str,
    query: &str,
    control: &StorageReadControl,
) -> StorageBackendResult<Budgeted<AnalyzedText>> {
    control.check()?;
    let analyzer = index.search_analyzer_revision(field)?;
    let tokens = analyzer
        .analyze_tokens_budgeted(query, control.memory(), || {
            control.check().map_err(|_| AnalysisError::Cancelled)
        })
        .map_err(|error| analysis_error(error, control))?;
    control.check()?;
    Ok(tokens)
}

/// Count emitted query terms without constructing a second term collection.
pub fn query_term_count(
    index: &dyn InvertedIndex,
    field: &str,
    query: &str,
    control: &StorageReadControl,
) -> StorageBackendResult<usize> {
    Ok(query_tokens(index, field, query, control)?.tokens().len())
}

/// Count documents containing one already analyzed Unicode term.
pub fn term_document_frequency(
    index: &dyn InvertedIndex,
    field: &str,
    term: &str,
    control: &StorageReadControl,
) -> StorageBackendResult<u64> {
    let key = TokenTermKey::from_text_budgeted(term, control.memory(), || control.check())?;
    index.doc_freq_key_budgeted(field, &key, control)
}

fn visit_query_frequencies(
    index: &dyn InvertedIndex,
    field: &str,
    query: &str,
    control: &StorageReadControl,
    mut visit: impl FnMut(TokenTerm, u64) -> StorageBackendResult<()>,
) -> StorageBackendResult<()> {
    let (tokens, _memory) = query_tokens(index, field, query, control)?.into_parts();
    for token in tokens.into_tokens() {
        control.check()?;
        let key =
            TokenTermKey::from_term_budgeted(token.term(), control.memory(), || control.check())?;
        let frequency = index.doc_freq_key_budgeted(field, &key, control)?;
        visit(token.into_term(), frequency)?;
    }
    control.check()
}

/// Return each emitted query term and its document frequency in analyzer order.
/// Move each term buffer into the result. A non-Unicode term cannot be represented
/// by this API and must not be silently substituted with a different key.
pub fn query_term_document_frequencies(
    index: &dyn InvertedIndex,
    field: &str,
    query: &str,
    control: &StorageReadControl,
) -> StorageBackendResult<Vec<(String, u64)>> {
    let mut output = BudgetedVec::new(control.memory());
    visit_query_frequencies(index, field, query, control, |term, frequency| {
        output.push((term.into_string()?, frequency))?;
        Ok(())
    })?;
    Ok(output.into_parts().0)
}

/// Sum frequencies in original field and emitted-term order, including repeated and raw UTF-16 terms. Each term key retires after its read; the analyzer output remains owned until the field is complete.
pub fn query_document_frequency(
    index: &dyn InvertedIndex,
    field: Option<&str>,
    query: &str,
    control: &StorageReadControl,
) -> StorageBackendResult<u64> {
    control.check()?;
    let mut frequency = 0_u64;
    let mut observe = |field: &str| -> StorageBackendResult<()> {
        visit_query_frequencies(index, field, query, control, |_, count| {
            frequency = frequency.saturating_add(count);
            Ok(())
        })
    };
    if let Some(field) = field {
        observe(field)?;
    } else {
        let fields = index.field_names_budgeted(control)?;
        for field in fields.iter() {
            observe(field)?;
        }
    }
    control.check()?;
    Ok(frequency)
}

#[cfg(test)]
mod tests;
