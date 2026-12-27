//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve SQL diagnostics carried through catalog storage errors.
use crate::SQLError;

pub fn storage_error(action: &str, err: &(dyn std::error::Error + 'static)) -> SQLError {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(error) = source {
        if let Some(error) = error.downcast_ref::<SQLError>() {
            // A catalog read or write can return a positioned diagnostic, a typed
            // cancellation or a complete chain of procedural and SQL contexts.
            return error.clone();
        }
        source = error.source();
    }
    SQLError::Internal(format!("{action} failed in storage backend: {err}"))
}

pub fn dml_storage_error(action: &str, err: impl std::fmt::Display) -> SQLError {
    SQLError::Internal(format!("{action} failed in storage backend: {err}"))
}

/// Add storage context to a raw catalog failure while preserving admission, cancellation and SQL diagnostics from a controlled reader.
pub fn dml_storage_error_with_control(
    action: &str,
    error: SQLError,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> SQLError {
    match error {
        SQLError::Internal(message) => match control.format(format_args!(
            "{action} failed in storage backend: {message}"
        )) {
            Ok(message) => SQLError::Internal(message.into_parts().0),
            Err(error) => error.into(),
        },
        error => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Debug)]
    struct CatalogFailure(SQLError);
    impl std::fmt::Display for CatalogFailure {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("catalog lookup failed")
        }
    }
    impl std::error::Error for CatalogFailure {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }
    #[test]
    fn catalog_error_chain_preserves_the_embedded_sql_diagnostic() {
        let original = SQLError::Routine {
            sqlstate: "42501".into(),
            message: "permission denied for schema secret".into(),
        };
        let expected = original.to_string();
        let error = storage_error("column type coercion", &CatalogFailure(original));
        assert_eq!(error.sqlstate(), Some("42501"));
        assert_eq!(error.to_string(), expected);
    }
    #[test]
    fn catalog_error_chain_keeps_diagnostic_detail_and_hint() {
        let original = SQLError::Diagnostic {
            sqlstate: "42501".into(),
            message: "permission denied to create \"pg_catalog.t\"".into(),
            detail: Some("System catalog modifications are currently disallowed.".into()),
            hint: None,
        };
        let error = storage_error("CREATE TABLE", &CatalogFailure(original));
        assert!(matches!(
            error,
            SQLError::Diagnostic { sqlstate, detail: Some(detail), .. }
                if sqlstate == "42501" && detail == "System catalog modifications are currently disallowed."
        ));
    }
    #[test]
    fn catalog_errors_keep_structured_fields_through_sql_context() {
        let original = SQLError::Diagnostic {
            sqlstate: "23505".into(),
            message: "collision".into(),
            detail: Some("duplicate".into()),
            hint: Some("repair".into()),
        }
        .on_table_constraint("public.items", "items_name")
        .with_context("setup");
        let recovered = storage_error("build index", &CatalogFailure(original));
        assert_eq!(recovered.detail(), Some("duplicate"));
        assert_eq!(recovered.hint(), Some("repair"));
        assert_eq!(recovered.context(), Some("setup"));
        let names = recovered.objects().unwrap();
        assert_eq!(names.constraint.as_deref(), Some("items_name"));
        assert_eq!(names.table.as_deref(), Some("items"));
    }
    #[test]
    fn plain_catalog_errors_retain_the_operation_context() {
        let error = std::io::Error::other("unavailable");
        assert!(
            matches!(storage_error("column type coercion", &error), SQLError::Internal(message) if message == "column type coercion failed in storage backend: unavailable")
        );
    }
}
