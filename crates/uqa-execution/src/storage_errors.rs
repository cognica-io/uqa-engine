//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Typed transaction and resource diagnostics across execution storage capabilities.

use uqa_core::{JsonbKeyError, ValueRetentionError};
use uqa_sql::SQLError;

/// Preserve the native cause when a SQL catalog operation crosses a storage boundary.
pub fn from_sql_error(
    error: SQLError,
    diagnostic: impl FnOnce(SQLError) -> uqa_storage::StorageBackendError,
) -> uqa_storage::StorageBackendError {
    match error.native_resource_error() {
        Some(cause) => cause.into(),
        None => diagnostic(error),
    }
}

/// Attach the storage operation to an ordinary SQL diagnostic from a catalog read.
pub fn catalog_read_error(
    operation: &'static str,
    error: SQLError,
) -> uqa_storage::StorageBackendError {
    from_sql_error(error, |error| {
        uqa_storage::StorageBackendError::backend(operation, error)
    })
}

/// Keep cancellation, memory limits and serialization conflicts typed across storage reads, observations and mutations.
pub fn storage_error(action: &str, error: &uqa_storage::StorageBackendError) -> SQLError {
    if let Some(outcome) = error.transaction_outcome() {
        return transaction_error(action, error, outcome);
    }
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(source) = cause {
        if let Some(limit @ uqa_graph::GraphStoreError::LabelLimit) = source.downcast_ref() {
            return SQLError::Diagnostic {
                sqlstate: "54000".into(),
                message: limit.to_string(),
                detail: None,
                hint: Some(format!(
                    "The maximum number of labels in a graph is {}",
                    uqa_graph::MAX_GRAPHID_LABEL_ID
                )),
            };
        }
        if matches!(
            source.downcast_ref::<uqa_storage::mvcc::VersionError>(),
            Some(uqa_storage::mvcc::VersionError::ReceiptRetentionExhausted { .. })
        ) {
            return SQLError::Routine {
                sqlstate: "53400".into(),
                message: format!("{action}: {error}"),
            };
        }
        // Transparent Core wrappers forward their inner source and may terminate the error chain themselves.
        let cancelled = match source.downcast_ref::<uqa_storage::StorageBackendError>() {
            Some(uqa_storage::StorageBackendError::Cancelled(cancelled)) => Some(cancelled),
            _ => source.downcast_ref::<uqa_core::QueryCancelled>(),
        }
        .or_else(|| match source.downcast_ref::<ValueRetentionError>() {
            Some(ValueRetentionError::Cancelled(cancelled)) => Some(cancelled),
            _ => None,
        })
        .or_else(|| match source.downcast_ref::<JsonbKeyError>() {
            Some(JsonbKeyError::Cancelled(cancelled)) => Some(cancelled),
            _ => None,
        });
        if let Some(cancelled) = cancelled {
            return SQLError::Cancelled(*cancelled);
        }
        if matches!(
            source.downcast_ref::<uqa_storage::StorageBackendError>(),
            Some(uqa_storage::StorageBackendError::Memory(_))
        ) || source.is::<uqa_core::memory::MemoryError>()
            || matches!(
                source.downcast_ref::<ValueRetentionError>(),
                Some(ValueRetentionError::Memory(_))
            )
            || matches!(
                source.downcast_ref::<JsonbKeyError>(),
                Some(JsonbKeyError::Memory(_))
            )
        {
            return SQLError::Routine {
                sqlstate: "53200".into(),
                message: format!("{action}: {error}"),
            };
        }
        if matches!(
            source.downcast_ref::<uqa_storage::mvcc::VersionError>(),
            Some(uqa_storage::mvcc::VersionError::CounterOverflow)
        ) {
            return SQLError::Routine {
                sqlstate: "22003".into(),
                message: format!("{action}: {error}"),
            };
        }
        if matches!(
            source.downcast_ref::<uqa_storage::mvcc::VersionError>(),
            Some(
                uqa_storage::mvcc::VersionError::WriteConflict { .. }
                    | uqa_storage::mvcc::VersionError::ReadConflict { .. }
                    | uqa_storage::mvcc::VersionError::ModelValueConflict
                    | uqa_storage::mvcc::VersionError::SerializationConflict { .. }
            )
        ) {
            return SQLError::Routine {
                sqlstate: "40001".into(),
                message: format!("{action} could not serialize storage changes: {error}"),
            };
        }
        if matches!(
            source.downcast_ref::<uqa_graph::GraphStoreError>(),
            Some(uqa_graph::GraphStoreError::SerializationFailure(_))
        ) || matches!(
            source.downcast_ref::<uqa_graph::cypher::CypherError>(),
            Some(uqa_graph::cypher::CypherError::SerializationFailure(_))
        ) {
            return SQLError::Routine {
                sqlstate: "40001".into(),
                message: format!("{action}: {error}"),
            };
        }
        cause = source.source();
    }
    uqa_sql::catalog::errors::storage_error(action, error)
}

fn transaction_error(
    action: &str,
    error: &uqa_storage::StorageBackendError,
    outcome: uqa_storage::mvcc::TransactionOutcome,
) -> SQLError {
    use uqa_storage::mvcc::TransactionOutcome;
    match outcome {
        TransactionOutcome::Aborted(transaction) => SQLError::Routine {
            sqlstate: "25000".into(),
            message: format!(
                "{action} cannot commit transaction {transaction:?}: it was already aborted"
            ),
        },
        TransactionOutcome::Indeterminate(transaction) => SQLError::Routine {
            sqlstate: "08007".into(),
            message: format!("transaction {transaction:?} requires commit resolution: {error}"),
        },
        TransactionOutcome::Committed(_) => {
            SQLError::Internal(format!("{action} failed after storage committed: {error}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_storage::{mvcc::VersionError, StorageBackendError};

    #[test]
    fn durable_receipt_capacity_preserves_its_configuration_limit_diagnostic() {
        let error = StorageBackendError::backend(
            "provider",
            VersionError::ReceiptRetentionExhausted { limit: 7 },
        );
        let sql = storage_error("allocate transaction", &error);
        assert_eq!(sql.sqlstate(), Some("53400"));
        assert!(sql.to_string().contains("7 entries"));
    }

    #[test]
    fn core_normalization_diagnostics_survive_provider_error_wrappers() {
        use uqa_core::{memory::MemoryError, QueryCancelled};

        for wrapped in [false, true] {
            for (error, state) in [
                (
                    StorageBackendError::backend(
                        "decimal",
                        ValueRetentionError::Memory(MemoryError::SizeOverflow),
                    ),
                    "53200",
                ),
                (
                    StorageBackendError::backend(
                        "decimal",
                        ValueRetentionError::Cancelled(QueryCancelled::USER_REQUEST),
                    ),
                    "57014",
                ),
                (
                    StorageBackendError::backend(
                        "jsonb",
                        JsonbKeyError::Memory(MemoryError::SizeOverflow),
                    ),
                    "53200",
                ),
                (
                    StorageBackendError::backend(
                        "jsonb",
                        JsonbKeyError::Cancelled(QueryCancelled::USER_REQUEST),
                    ),
                    "57014",
                ),
                (
                    StorageBackendError::backend("jsonb", JsonbKeyError::InvalidJson),
                    "XX000",
                ),
            ] {
                let error = if wrapped {
                    StorageBackendError::backend("provider", error)
                } else {
                    error
                };
                let actual = storage_error("normalize key", &error);
                assert_eq!(actual.sqlstate(), Some(state), "{actual}");
                if state == "57014" {
                    assert!(matches!(actual, SQLError::Cancelled(_)));
                }
            }
        }
    }

    #[test]
    fn completion_evidence_precedes_core_normalization_failures() {
        use uqa_core::{memory::MemoryError, QueryCancelled};
        use uqa_storage::mvcc::{CommitFailure, DatabaseId, StorageTransactionId};

        let transaction = StorageTransactionId::new(DatabaseId::from_bytes([1; 16]), 7).unwrap();
        for source in [
            StorageBackendError::backend(
                "decimal",
                ValueRetentionError::Memory(MemoryError::SizeOverflow),
            ),
            StorageBackendError::backend(
                "jsonb",
                JsonbKeyError::Cancelled(QueryCancelled::USER_REQUEST),
            ),
        ] {
            let error = StorageBackendError::backend(
                "receipt",
                CommitFailure::Indeterminate {
                    transaction,
                    source,
                },
            );
            assert_eq!(
                storage_error("complete transaction", &error).sqlstate(),
                Some("08007")
            );
        }
    }

    #[test]
    fn graph_diagnostics_keep_completion_evidence_ahead_of_nested_conflicts() {
        use uqa_storage::mvcc::{CommitFailure, DatabaseId, StorageTransactionId};
        let transaction = StorageTransactionId::new(DatabaseId::from_bytes([1; 16]), 7).unwrap();
        for (error, state) in [
            (
                StorageBackendError::backend(
                    "receipt",
                    CommitFailure::Indeterminate {
                        transaction,
                        source: VersionError::WriteConflict {
                            mutation: 0,
                            expected: None,
                            actual: None,
                        }
                        .into_storage_error(),
                    },
                ),
                "08007",
            ),
            (
                VersionError::AlreadyAborted(transaction).into_storage_error(),
                "25000",
            ),
        ] {
            let cypher =
                uqa_graph::cypher::CypherError::from(uqa_graph::GraphStoreError::from(error));
            let error = StorageBackendError::backend("graph", cypher);
            assert_eq!(
                storage_error("complete graph", &error).sqlstate(),
                Some(state)
            );
        }
    }

    #[test]
    fn age_label_exhaustion_keeps_its_sqlstate_and_hint_through_sql_and_cypher() {
        let limit = uqa_graph::GraphStoreError::LabelLimit;
        let cypher = uqa_graph::cypher::CypherError::from(uqa_graph::GraphStoreError::LabelLimit);
        for error in [
            StorageBackendError::backend("create graph label", limit),
            StorageBackendError::backend("Cypher", cypher),
        ] {
            let actual = storage_error("graph mutation", &error);
            assert!(
                matches!(actual, SQLError::Diagnostic { ref sqlstate, ref message, detail: None, hint: Some(ref hint) } if sqlstate == "54000" && message == "no more new labels are available" && hint == "The maximum number of labels in a graph is 65535"),
                "{actual:?}"
            );
        }
    }

    #[test]
    fn graph_and_cypher_keep_transaction_and_resource_diagnostics() {
        for cypher in [false, true] {
            for (error, state) in [
                (
                    StorageBackendError::from(uqa_core::QueryCancelled::USER_REQUEST),
                    "57014",
                ),
                (
                    StorageBackendError::backend("fixture", uqa_core::QueryCancelled::USER_REQUEST),
                    "57014",
                ),
                (
                    StorageBackendError::from(uqa_core::memory::MemoryError::SizeOverflow),
                    "53200",
                ),
                (
                    StorageBackendError::backend(
                        "fixture",
                        uqa_core::memory::MemoryError::SizeOverflow,
                    ),
                    "53200",
                ),
                (
                    VersionError::WriteConflict {
                        mutation: 1,
                        expected: None,
                        actual: None,
                    }
                    .into_storage_error(),
                    "40001",
                ),
            ] {
                let graph = uqa_graph::GraphStoreError::from(StorageBackendError::backend(
                    "fixture", error,
                ));
                let error = if cypher {
                    StorageBackendError::backend(
                        "cypher",
                        uqa_graph::cypher::CypherError::from(graph),
                    )
                } else {
                    StorageBackendError::backend("graph", graph)
                };
                let actual = storage_error("execute graph", &error);
                assert_eq!(actual.sqlstate(), Some(state), "{actual}");
                if state == "57014" {
                    assert!(matches!(actual, SQLError::Cancelled(_)));
                }
            }
        }
        for error in [
            StorageBackendError::backend(
                "graph",
                uqa_graph::GraphStoreError::SerializationFailure("stale entity".into()),
            ),
            StorageBackendError::backend(
                "cypher",
                uqa_graph::cypher::CypherError::SerializationFailure("stale entity".into()),
            ),
        ] {
            assert_eq!(
                storage_error("graph mutation", &error).sqlstate(),
                Some("40001")
            );
        }
    }

    #[test]
    fn transaction_diagnostics_survive_provider_error_wrappers() {
        for wrapped in [false, true] {
            let errors = [
                (
                    StorageBackendError::from(uqa_core::QueryCancelled::USER_REQUEST),
                    "57014",
                ),
                (
                    StorageBackendError::from(uqa_core::memory::MemoryError::SizeOverflow),
                    "53200",
                ),
                (
                    VersionError::WriteConflict {
                        mutation: 0,
                        expected: None,
                        actual: None,
                    }
                    .into_storage_error(),
                    "40001",
                ),
                (
                    VersionError::ReadConflict {
                        dependency: 0,
                        expected: None,
                        actual: None,
                    }
                    .into_storage_error(),
                    "40001",
                ),
                (
                    VersionError::SerializationConflict {
                        transaction: uqa_storage::mvcc::SerializableTransactionId::new(
                            uqa_storage::mvcc::DatabaseId::from_bytes([1; 16]),
                            [2; 16],
                            1,
                        )
                        .unwrap(),
                    }
                    .into_storage_error(),
                    "40001",
                ),
                (
                    StorageBackendError::backend(
                        "fixture",
                        SQLError::Routine {
                            sqlstate: "22003".into(),
                            message: "identity out of range".into(),
                        },
                    ),
                    "22003",
                ),
            ];
            for (error, state) in errors {
                let error = if wrapped {
                    StorageBackendError::backend("wrapped", error)
                } else {
                    error
                };
                let result = storage_error("reserve identity", &error);
                assert_eq!(result.sqlstate(), Some(state), "{result}");
                if state == "57014" {
                    assert!(matches!(result, SQLError::Cancelled(_)));
                }
            }
        }
        let error = storage_error(
            "observe identity",
            &StorageBackendError::Other("unavailable".into()),
        );
        assert_eq!(error.sqlstate(), Some("XX000"));
        assert!(error.to_string().contains("observe identity"));
    }
}
