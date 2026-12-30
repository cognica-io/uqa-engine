//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Error types surfaced by the SQL compiler and executor.

mod objects;
pub use objects::DiagnosticObjects;

/// Diagnostics for a written reference preserve explicit qualification and decode identifier quoting.
pub struct RequestedRelationName<'a>(pub &'a str);

impl std::fmt::Display for RequestedRelationName<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Some(reference) = uqa_core::RelationIdentity::borrowed_reference(self.0) else {
            return formatter.write_str(self.0);
        };
        if let Some(schema) = reference.schema {
            write!(formatter, "{schema}.")?;
        }
        write!(formatter, "{}", reference.name)
    }
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum SQLError {
    #[error("{0}")]
    Parse(String),
    #[cfg(feature = "parser-diagnostics")]
    /// Original parser diagnostics, including its one-based character position.
    #[error("{0}")]
    ParseDiagnostic(Box<pg_query::Diagnostic>),
    #[error("{0}")]
    Unsupported(String),
    /// The host configured this SQL session to require an independently owned notification subscription.
    #[error("LISTEN and UNLISTEN require a notification subscription")]
    NotificationRequiresSubscription,
    #[error("relation \"{}\" does not exist", RequestedRelationName(.0))]
    UnknownTable(String),
    #[error("column \"{0}\" does not exist")]
    UnknownColumn(String),
    #[error("column reference \"{0}\" is ambiguous")]
    AmbiguousColumn(String),
    #[error("unknown function: {0}")]
    UnknownFunction(String),
    #[error("type mismatch: {0}")]
    TypeMismatch(String),
    #[error("invalid argument count for `{name}`: expected {expected}, got {actual}")]
    BadArity {
        name: String,
        expected: String,
        actual: usize,
    },
    #[error("No value supplied for parameter ${0}")]
    MissingParam(usize),
    #[error("vector dimension mismatch: expected {expected}, got {actual}")]
    VectorDimMismatch { expected: usize, actual: usize },
    #[error(
        "{function_name}: column `{table}.{field}` has no text index; create one with CREATE INDEX ... ON {table} USING gin ({field})"
    )]
    TextIndexRequired {
        function_name: String,
        table: String,
        field: String,
    },
    #[error("{0}")]
    Cancelled(#[from] uqa_core::QueryCancelled),
    #[error("{0}")]
    Memory(#[from] uqa_core::memory::MemoryError),
    /// An owned host callback diagnostic. Its typed cause survives workers,
    /// routine context, cleanup and cloning without a thread-local side channel.
    #[error("{0}")]
    Host(#[source] std::sync::Arc<dyn std::error::Error + Send + Sync>),
    /// Error raised by (or on behalf of) a user-defined SQL /
    /// `PL/pgSQL` routine. Carries an explicit `SQLSTATE` so
    /// `EXCEPTION WHEN <condition>` handlers and `SQLSTATE` /
    /// `SQLERRM` report the same code `PostgreSQL` would.
    #[error("{message}")]
    Routine { sqlstate: String, message: String },
    /// A SQL diagnostic whose original message allowance survives shared ownership and enclosing error context.
    #[error("{0}")]
    RetainedRoutine(#[source] std::sync::Arc<retained::RetainedRoutineDiagnostic>),
    /// A primary SQL error with separate `PostgreSQL` diagnostic fields. `SQLERRM` and `Display` expose only the primary message; protocol clients receive detail and hint independently.
    #[error("{message}")]
    Diagnostic {
        sqlstate: String,
        message: String,
        detail: Option<String>,
        hint: Option<String>,
    },
    /// Object names supplied by the operation that detected the failure.
    #[error("{source}")]
    Objects {
        source: Box<Self>,
        names: Box<DiagnosticObjects>,
    },
    /// Routine traceback, independent of the primary diagnostic and its typed cause.
    #[error("{source}")]
    Context { source: Box<Self>, context: String },
    /// A failed cleanup attached to the original, typed SQL error. The primary
    /// message and SQLSTATE remain unchanged; DETAIL includes both diagnostics.
    #[error("{source}")]
    Cleanup {
        source: Box<Self>,
        failures: Vec<(String, Self)>,
        detail: String,
    },
    /// Source position independent of the primary diagnostic and its typed cause.
    #[error("{source}")]
    Position { source: Box<Self>, position: u32 },
    /// A routine-body cursor that cannot be transposed into the submitted SQL.
    #[error("{source}")]
    InternalPosition {
        source: Box<Self>,
        position: u32,
        query: String,
    },
    #[error("internal error: {0}")]
    Internal(String),
}

impl SQLError {
    pub fn cross_database(reference: impl std::fmt::Display) -> Self {
        Self::Routine {
            sqlstate: "0A000".into(),
            message: format!("cross-database references are not implemented: {reference}"),
        }
    }

    pub fn improper_qualification(reference: impl std::fmt::Display) -> Self {
        Self::Routine {
            sqlstate: "42601".into(),
            message: format!("improper qualified name (too many dotted names): {reference}"),
        }
    }

    pub fn duplicate_alias(alias: &str) -> Self {
        Self::Routine {
            sqlstate: "42712".into(),
            message: format!("table name \"{alias}\" specified more than once"),
        }
    }

    pub fn ambiguous_range(qualifier: &str) -> Self {
        Self::Routine {
            sqlstate: "42P09".into(),
            message: format!("table reference \"{qualifier}\" is ambiguous"),
        }
    }

    pub fn missing_from_entry(qualifier: &str) -> Self {
        Self::Routine {
            sqlstate: "42P01".into(),
            message: format!("missing FROM-clause entry for table \"{qualifier}\""),
        }
    }

    /// Stable application error code, separate from the five-character SQLSTATE. Ordinary SQL errors do not acquire an application code.
    pub const fn code(&self) -> Option<&'static str> {
        match self {
            Self::NotificationRequiresSubscription => Some("NOTIFICATION_REQUIRES_SUBSCRIPTION"),
            Self::Objects { source, .. }
            | Self::Context { source, .. }
            | Self::Cleanup { source, .. }
            | Self::Position { source, .. }
            | Self::InternalPosition { source, .. } => source.code(),
            _ => None,
        }
    }

    /// SPI includes the executed statement in the stack unless a query cursor already identifies it.
    #[must_use]
    pub fn with_statement_context(self, describe: impl FnOnce() -> Option<String>) -> Self {
        if self.position().is_some() {
            return self;
        }
        match describe() {
            Some(frame) => self.with_context(frame),
            None => self,
        }
    }

    #[must_use]
    pub fn sql_statement_context(statement: &str) -> String {
        format!("SQL statement \"{statement}\"")
    }

    /// Append an enclosing routine frame after the innermost error context.
    pub fn with_context(self, frame: impl AsRef<str>) -> Self {
        match self {
            Self::Objects { source, names } => Self::Objects {
                source: Box::new(source.with_context(frame)),
                names,
            },
            Self::Cleanup {
                source,
                failures,
                detail,
            } => Self::Cleanup {
                source: Box::new(source.with_context(frame)),
                failures,
                detail,
            },
            Self::InternalPosition {
                source,
                position,
                query,
            } => Self::InternalPosition {
                source: Box::new(source.with_context(frame)),
                position,
                query,
            },
            Self::Position { source, position } => Self::Position {
                source: Box::new(source.with_context(frame)),
                position,
            },
            Self::Context {
                source,
                mut context,
            } => {
                context.push('\n');
                context.push_str(frame.as_ref());
                Self::Context { source, context }
            }
            source => Self::Context {
                source: Box::new(source),
                context: frame.as_ref().to_owned(),
            },
        }
    }

    /// `PostgreSQL` CONTEXT, with inner frames before their callers.
    pub fn context(&self) -> Option<&str> {
        match self {
            Self::Context { context, .. } => Some(context),
            Self::Objects { source, .. }
            | Self::Cleanup { source, .. }
            | Self::Position { source, .. }
            | Self::InternalPosition { source, .. } => source.context(),
            _ => None,
        }
    }

    /// The typed primary error, unaffected by an attached routine traceback.
    pub fn primary(&self) -> &Self {
        match self {
            Self::RetainedRoutine(source) => &source.error,
            Self::Objects { source, .. }
            | Self::Context { source, .. }
            | Self::Cleanup { source, .. }
            | Self::Position { source, .. }
            | Self::InternalPosition { source, .. } => source.primary(),
            _ => self,
        }
    }

    /// Recover a native cancellation or allocation failure across SQL diagnostic context.
    pub fn native_resource_error(&self) -> Option<uqa_core::ValueRetentionError> {
        match self.primary() {
            Self::Cancelled(error) => Some((*error).into()),
            Self::Memory(error) => Some(error.clone().into()),
            _ => None,
        }
    }

    /// Preserve the innermost reference's source position without changing its typed diagnostic.
    pub fn at_position(self, position: Option<u32>) -> Self {
        match position.filter(|position| *position != 0) {
            Some(position) if self.position().is_none() && self.internal_position().is_none() => {
                Self::Position {
                    source: Box::new(self),
                    position,
                }
            }
            _ => self,
        }
    }

    /// Position within `internal_query`, separate from the submitted SQL cursor.
    pub fn internal_position(&self) -> Option<u32> {
        match self {
            Self::InternalPosition { position, .. } => Some(*position),
            Self::Objects { source, .. }
            | Self::Context { source, .. }
            | Self::Cleanup { source, .. }
            | Self::Position { source, .. } => source.internal_position(),
            _ => None,
        }
    }

    /// Routine source for an internal diagnostic cursor.
    pub fn internal_query(&self) -> Option<&str> {
        match self {
            Self::InternalPosition { query, .. } => Some(query),
            Self::Objects { source, .. }
            | Self::Context { source, .. }
            | Self::Cleanup { source, .. }
            | Self::Position { source, .. } => source.internal_query(),
            _ => None,
        }
    }

    pub fn in_routine_source(
        self,
        body: &str,
        origin: Option<&crate::ast::RoutineBodyOrigin>,
    ) -> Self {
        let Some(position) = self.position() else {
            return self;
        };
        let source = self.without_position();
        match origin.and_then(|origin| origin.position(position)) {
            Some(position) => source.at_position(Some(position)),
            None => Self::InternalPosition {
                source: Box::new(source),
                position,
                query: body.to_owned(),
            },
        }
    }

    fn without_position(self) -> Self {
        match self {
            Self::Objects { source, names } => Self::Objects {
                source: Box::new(source.without_position()),
                names,
            },
            Self::Position { source, .. } => source.without_position(),
            Self::Context { source, context } => Self::Context {
                source: Box::new(source.without_position()),
                context,
            },
            Self::Cleanup {
                source,
                failures,
                detail,
            } => Self::Cleanup {
                source: Box::new(source.without_position()),
                failures,
                detail,
            },
            #[cfg(feature = "parser-diagnostics")]
            Self::ParseDiagnostic(mut diagnostic) => {
                diagnostic.cursor_position = 0;
                Self::ParseDiagnostic(diagnostic)
            }
            _ => self,
        }
    }

    /// `ParseFuncOrColumn`'s error when no function matches a call: `signature` is the name with its argument types, as `func_signature_string` spells it.
    pub fn undefined_function_call(signature: &str) -> Self {
        Self::Diagnostic {
            sqlstate: "42883".into(),
            message: format!("function {signature} does not exist"),
            detail: None,
            hint: Some(
                "No function matches the given name and argument types. You might need to add explicit type casts."
                    .into(),
            ),
        }
    }

    /// `ParseFuncOrColumn`'s error when more than one function matches a call equally well.
    pub fn ambiguous_function_call(signature: &str) -> Self {
        Self::Diagnostic {
            sqlstate: "42725".into(),
            message: format!("function {signature} is not unique"),
            detail: None,
            hint: Some(
                "Could not choose a best candidate function. You might need to add explicit type casts."
                    .into(),
            ),
        }
    }

    /// A failed call resolution in `ParseFuncOrColumn`'s terms: `42883` when no function matches and `42725` when no candidate is best, each with its hint.
    pub fn function_call_resolution(sqlstate: &str, signature: &str, suffix: &str) -> Self {
        match (sqlstate, suffix) {
            ("42883", "does not exist") => Self::undefined_function_call(signature),
            ("42725", "is not unique") => Self::ambiguous_function_call(signature),
            _ => Self::Routine {
                sqlstate: sqlstate.into(),
                message: format!("function {signature} {suffix}"),
            },
        }
    }

    pub fn unknown_qualified_column(qualifier: &str, column: &str) -> Self {
        Self::Routine {
            sqlstate: "42703".into(),
            message: format!("column {qualifier}.{column} does not exist"),
        }
    }

    /// `PostgreSQL` `SQLSTATE` code for the error, mirroring the
    /// the current exception-to-state mapping. `None` for
    /// errors that do not carry a defined `SQLSTATE`.
    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            SQLError::RetainedRoutine(source) => source.error.sqlstate(),
            SQLError::Objects { source, .. }
            | SQLError::Context { source, .. }
            | SQLError::Cleanup { source, .. }
            | SQLError::Position { source, .. }
            | SQLError::InternalPosition { source, .. } => source.sqlstate(),
            SQLError::Cancelled(cancelled) => Some(cancelled.sqlstate()),
            SQLError::Memory(_) => Some("53200"), // out_of_memory
            SQLError::Host(_) => Some("38000"),   // external_routine_exception
            SQLError::Parse(_) => Some("42601"),  // syntax_error
            #[cfg(feature = "parser-diagnostics")]
            SQLError::ParseDiagnostic(diagnostic) => Some(&diagnostic.sqlstate),
            SQLError::Unsupported(_) | SQLError::NotificationRequiresSubscription => Some("0A000"), // feature_not_supported
            SQLError::UnknownTable(_) => Some("42P01"), // undefined_table
            SQLError::UnknownColumn(_) => Some("42703"), // undefined_column
            SQLError::AmbiguousColumn(_) => Some("42702"), // ambiguous_column
            SQLError::UnknownFunction(_) => Some("42883"), // undefined_function
            SQLError::TypeMismatch(_) | SQLError::TextIndexRequired { .. } => Some("42804"), // datatype_mismatch
            SQLError::BadArity { .. } => Some("42883"), // undefined_function (PG)
            SQLError::MissingParam(_) => Some("S1002"), // ERRCODE_INVALID_PARAMETER_VALUE
            SQLError::VectorDimMismatch { .. } => Some("22023"), // invalid_parameter_value
            SQLError::Routine { sqlstate, .. } | SQLError::Diagnostic { sqlstate, .. } => {
                Some(sqlstate)
            }
            SQLError::Internal(_) => Some("XX000"), // internal_error
        }
    }

    /// `PostgreSQL` DETAIL field, reported separately from the primary message.
    pub fn detail(&self) -> Option<&str> {
        match self {
            SQLError::RetainedRoutine(source) => source.error.detail(),
            SQLError::Objects { source, .. }
            | SQLError::Context { source, .. }
            | SQLError::Position { source, .. }
            | SQLError::InternalPosition { source, .. } => source.detail(),
            SQLError::Diagnostic { detail, .. } => detail.as_deref(),
            SQLError::Cleanup { detail, .. } => Some(detail),
            #[cfg(feature = "parser-diagnostics")]
            SQLError::ParseDiagnostic(diagnostic) => diagnostic.detail.as_deref(),
            _ => None,
        }
    }

    /// `PostgreSQL` HINT field, reported separately from the primary message.
    pub fn hint(&self) -> Option<&str> {
        match self {
            SQLError::Objects { source, .. }
            | SQLError::Context { source, .. }
            | SQLError::Cleanup { source, .. }
            | SQLError::Position { source, .. }
            | SQLError::InternalPosition { source, .. } => source.hint(),
            SQLError::Diagnostic { hint, .. } => hint.as_deref(),
            #[cfg(feature = "parser-diagnostics")]
            SQLError::ParseDiagnostic(diagnostic) => diagnostic.hint.as_deref(),
            _ => None,
        }
    }

    /// One-based character position in the original submitted SQL.
    pub fn position(&self) -> Option<u32> {
        match self {
            Self::Objects { source, .. }
            | Self::Context { source, .. }
            | Self::Cleanup { source, .. } => source.position(),
            Self::Position { position, .. } => Some(*position),
            #[cfg(feature = "parser-diagnostics")]
            Self::ParseDiagnostic(diagnostic) => u32::try_from(diagnostic.cursor_position)
                .ok()
                .filter(|position| *position != 0),
            _ => None,
        }
    }
}

mod cleanup;
mod retained;

pub type Result<T> = std::result::Result<T, SQLError>;

#[cfg(feature = "parser-diagnostics")]
impl From<pg_query::Error> for SQLError {
    fn from(value: pg_query::Error) -> Self {
        match value {
            pg_query::Error::ParseDiagnostic(diagnostic) => Self::ParseDiagnostic(diagnostic),
            pg_query::Error::Parse(message) => Self::Parse(message),
            other => Self::Parse(other.to_string()),
        }
    }
}

impl From<uqa_core::agtype::AGEConversionError> for SQLError {
    fn from(error: uqa_core::agtype::AGEConversionError) -> Self {
        Self::Diagnostic {
            sqlstate: error.sqlstate.into(),
            message: error.message,
            detail: error.detail,
            hint: None,
        }
    }
}

impl From<uqa_core::image_io::ImageIoError> for SQLError {
    fn from(error: uqa_core::image_io::ImageIoError) -> Self {
        use uqa_core::image_io::ImageIoError;
        match error {
            ImageIoError::Memory(error) => error.into(),
            ImageIoError::Cancelled(error) => error.into(),
            ImageIoError::Invalid => Self::Routine {
                sqlstate: "XX001".into(),
                message: "invalid catalog image framing".into(),
            },
            ImageIoError::Io(error) => Self::Host(std::sync::Arc::new(error)),
        }
    }
}

impl From<uqa_core::ValueRetentionError> for SQLError {
    fn from(error: uqa_core::ValueRetentionError) -> Self {
        match error {
            uqa_core::ValueRetentionError::Memory(error) => error.into(),
            uqa_core::ValueRetentionError::Cancelled(error) => error.into(),
            error @ uqa_core::ValueRetentionError::Malformed { .. } => Self::Routine {
                sqlstate: "XX001".into(),
                message: error.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn undefined_table_displays_decoded_names_and_retains_the_lookup_reference() {
        for (reference, displayed) in [
            ("pg_catalog.missing", "pg_catalog.missing"),
            (r#""PG_OPERATOR""#, "PG_OPERATOR"),
            (r#""a.b""#, "a.b"),
            (r#""M.ixed"."Q""R.S""#, "M.ixed.Q\"R.S"),
        ] {
            let error = super::SQLError::UnknownTable(reference.into());
            assert_eq!(error.sqlstate(), Some("42P01"));
            assert_eq!(
                error.to_string(),
                format!("relation \"{displayed}\" does not exist")
            );
            assert!(matches!(error, super::SQLError::UnknownTable(name) if name == reference));
        }
    }

    #[test]
    fn host_cause_survives_clone_context_position_and_cleanup() {
        #[derive(Debug, thiserror::Error)]
        #[error("host diagnostic")]
        struct Failure(u32);
        let error = super::SQLError::Host(std::sync::Arc::new(Failure(73)))
            .with_context("routine frame")
            .at_position(Some(11))
            .with_cleanup(
                super::SQLError::Internal("cleanup failed".into()),
                "close host state",
            );
        let cloned = error.clone();
        drop(error);
        let super::SQLError::Host(source) = cloned.primary() else {
            panic!("typed host cause lost")
        };
        assert_eq!(source.downcast_ref::<Failure>().unwrap().0, 73);
        assert_eq!(
            std::error::Error::source(cloned.primary())
                .unwrap()
                .downcast_ref::<std::sync::Arc<dyn std::error::Error + Send + Sync>>()
                .unwrap()
                .downcast_ref::<Failure>()
                .unwrap()
                .0,
            73
        );
        assert_eq!(cloned.sqlstate(), Some("38000"));
        assert_eq!(cloned.to_string(), "host diagnostic");
        assert_eq!(cloned.context(), Some("routine frame"));
        assert_eq!(cloned.position(), Some(11));
        assert!(cloned.detail().unwrap().contains("cleanup failed"));
    }

    #[test]
    fn source_positions_preserve_typed_errors_and_nested_context() {
        let error = super::SQLError::Diagnostic {
            sqlstate: "42P10".into(),
            message: "invalid reference".into(),
            detail: Some("invalid join type".into()),
            hint: Some("hint".into()),
        }
        .with_context("inner")
        .at_position(Some(17))
        .with_context("outer")
        .at_position(Some(29));
        assert_eq!(error.position(), Some(17));
        assert_eq!(error.context(), Some("inner\nouter"));
        assert_eq!(error.sqlstate(), Some("42P10"));
        assert_eq!(error.to_string(), "invalid reference");
        assert_eq!(error.detail(), Some("invalid join type"));
        assert_eq!(error.hint(), Some("hint"));
        assert!(matches!(
            error.primary(),
            super::SQLError::Diagnostic { .. }
        ));
        let cancelled =
            super::SQLError::Cancelled(uqa_core::QueryCancelled::USER_REQUEST).at_position(Some(3));
        assert!(matches!(cancelled.primary(), super::SQLError::Cancelled(_)));
        let subscription = super::SQLError::NotificationRequiresSubscription.at_position(Some(2));
        assert_eq!(
            subscription.code(),
            Some("NOTIFICATION_REQUIRES_SUBSCRIPTION")
        );
    }

    use super::SQLError;

    #[test]
    fn routine_frames_preserve_primary_fields_and_typed_cancellation() {
        let error = SQLError::Diagnostic {
            sqlstate: "22012".into(),
            message: "division by zero".into(),
            detail: Some("original detail".into()),
            hint: Some("original hint".into()),
        }
        .with_context("inner routine")
        .with_context("outer routine");
        assert_eq!(error.to_string(), "division by zero");
        assert_eq!(error.sqlstate(), Some("22012"));
        assert_eq!(error.detail(), Some("original detail"));
        assert_eq!(error.hint(), Some("original hint"));
        assert_eq!(error.context(), Some("inner routine\nouter routine"));
        assert!(matches!(error.primary(), SQLError::Diagnostic { .. }));

        let cancelled = SQLError::Cancelled(uqa_core::QueryCancelled::USER_REQUEST)
            .with_context("interrupted routine");
        assert_eq!(cancelled.sqlstate(), Some("57014"));
        assert!(matches!(cancelled.primary(), SQLError::Cancelled(_)));
    }
}
