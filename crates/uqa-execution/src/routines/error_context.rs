//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Procedural traceback names preserve the primary failure even when catalog lookup fails.

use super::{transaction::RoutineSessionId, ColumnType, Interpreter, PLpgSQLStmt};
use std::{cell::RefCell, sync::Arc};
use uqa_sql::plpgsql::PLpgSQLSource;

#[derive(Clone, Copy)]
pub(super) enum Location {
    Statement { line: i64, kind: &'static str },
    Initialization { line: i64 },
}

impl Location {
    pub(super) fn statement(line: i64, statement: &PLpgSQLStmt) -> Self {
        Self::Statement {
            line,
            kind: statement.diagnostic_kind(),
        }
    }

    fn describe(self, signature: &str) -> String {
        match self {
            Self::Statement { line, kind } => format!("PL/pgSQL function {signature} line {line} at {kind}"),
            Self::Initialization { line } => format!("PL/pgSQL function {signature} line {line} during statement block local variable initialization"),
        }
    }
}

// Like the procedural transaction stack, diagnostics follow synchronous
// invocation on this thread. One frame per invocation keeps nested statements
// in a block from appearing as separate calls.
#[derive(Clone)]
struct Frame {
    session: RoutineSessionId,
    oid: Option<u32>,
    anonymous: Option<Arc<str>>,
    statement: Option<Location>,
    source: Option<Arc<PLpgSQLSource>>,
}

thread_local! {
    static FRAMES:RefCell<Vec<Frame>> = const{RefCell::new(Vec::new())};
}

pub(super) struct Invocation;

impl Invocation {
    fn enter(frame: Frame) -> Self {
        FRAMES.with_borrow_mut(|frames| frames.push(frame));
        Self
    }
}

/// A referential action can enter PL/pgSQL from top-level SQL or from a
/// nested statement. Its frame must span successful and failing triggers.
pub(crate) fn with_action_statement<T>(
    session: RoutineSessionId,
    query: Option<String>,
    run: impl FnOnce() -> Result<T, uqa_sql::SQLError>,
) -> Result<T, uqa_sql::SQLError> {
    let Some(query) = query else { return run() };
    let source = Arc::new(PLpgSQLSource {
        query: query.into(),
        mode: uqa_sql::plpgsql::PLpgSQLParseMode::Statement,
    });
    let _invocation = Invocation::enter(Frame {
        session,
        oid: None,
        anonymous: None,
        statement: None,
        source: Some(Arc::clone(&source)),
    });
    run().map_err(|error| source.error_context(error))
}

impl Drop for Invocation {
    fn drop(&mut self) {
        FRAMES.with_borrow_mut(|frames| {
            frames.pop().expect("active procedural invocation");
        });
    }
}

struct Statement(Option<Location>);

impl Statement {
    fn enter(location: Location) -> Self {
        Self(FRAMES.with_borrow_mut(|frames| {
            frames
                .last_mut()
                .and_then(|frame| frame.statement.replace(location))
        }))
    }
}

impl Drop for Statement {
    fn drop(&mut self) {
        FRAMES.with_borrow_mut(|frames| {
            if let Some(frame) = frames.last_mut() {
                frame.statement = self.0;
            }
        });
    }
}

pub(super) struct SQL(Option<Arc<PLpgSQLSource>>);

impl SQL {
    pub(super) fn enter(source: &Arc<PLpgSQLSource>) -> Self {
        Self(FRAMES.with_borrow_mut(|frames| {
            frames
                .last_mut()
                .and_then(|frame| frame.source.replace(Arc::clone(source)))
        }))
    }
}

impl Drop for SQL {
    fn drop(&mut self) {
        FRAMES.with_borrow_mut(|frames| {
            if let Some(frame) = frames.last_mut() {
                frame.source = self.0.take();
            }
        });
    }
}

impl Interpreter<'_> {
    pub(super) fn enter_context(&self) -> Invocation {
        Invocation::enter(Frame {
            session: self.services.session,
            oid: self.def.catalog_oid,
            anonymous: self
                .def
                .catalog_oid
                .is_none()
                .then(|| Arc::from(self.def.name.as_str())),
            statement: None,
            source: None,
        })
    }

    fn procedure_label(&self, oid: u32) -> Option<String> {
        self.services
            .expressions
            .resolve_regtype_output(&ColumnType::Regprocedure, i64::from(oid))
            .ok()
            .flatten()
    }

    pub(super) fn current_context(&self) -> String {
        // Release the stack borrow before resolving signatures in the catalog.
        let active = FRAMES.with_borrow(|frames| {
            frames
                .iter()
                .rev()
                .take_while(|frame| frame.session == self.services.session)
                .cloned()
                .collect::<Vec<_>>()
        });
        let mut lines = Vec::new();
        for frame in active {
            if let Some(source) = frame.source {
                lines.push(source.context_description());
            }
            if let Some(location) = frame.statement {
                let signature = match frame.oid {
                    Some(oid) => self.procedure_label(oid).unwrap_or_else(|| oid.to_string()),
                    None => frame
                        .anonymous
                        .as_deref()
                        .expect("anonymous block label")
                        .to_owned(),
                };
                lines.push(location.describe(&signature));
            }
        }
        lines.join("\n")
    }

    pub(super) fn at_location<T>(
        &mut self,
        location: Location,
        run: impl FnOnce(&mut Self) -> Result<T, uqa_sql::SQLError>,
    ) -> Result<T, uqa_sql::SQLError> {
        let _location = Statement::enter(location);
        match run(self) {
            Err(error) if !self.error_context_attached => {
                self.error_context_attached = true;
                Err(error.with_context(location.describe(&self.context_signature())))
            }
            Ok(output) => {
                self.error_context_attached = false;
                Ok(output)
            }
            error => error,
        }
    }

    fn context_signature(&self) -> String {
        self.def
            .catalog_oid
            .and_then(|oid| self.procedure_label(oid))
            .unwrap_or_else(|| {
                if self.def.catalog_oid.is_none() {
                    return self.def.name.clone();
                }
                uqa_sql::routines::lifecycle::routine_signature_label(
                    &self.def.name,
                    &uqa_sql::routines::routine_signature_types(self.def),
                )
            })
    }
}
