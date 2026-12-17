//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Session-local extended-query names. A bound portal pins its prepared
//! definition even when the originating statement has been closed.

use crate::{results, transport::Transport, ServerError};
use std::{collections::BTreeMap, rc::Rc};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_engine::{Engine, PreparedStatement};
use uqa_pg_wire::{
    BackendMessage, Bind, CloseTarget, DescribeTarget, Execute, FormatCode, FrontendMessage, Parse,
};
use uqa_sql::{
    ast::ExpressionPseudoType,
    catalog::type_metadata::pg_type_oid,
    copy::ClientStatement,
    expr::{read_postgres_text_with_control, type_by_oid_with_control, EngineValueCatalog},
    prepared::statement_error,
    result::read_postgres_binary_with_control,
    ColumnType, RowSchema, SQLError, SQLParam, SQLResult,
};

#[derive(Default)]
pub(super) struct Protocol<'a> {
    statements: BTreeMap<String, Rc<Definition<'a>>>,
    portals: BTreeMap<String, Portal<'a>>,
    pub(super) discarding: bool,
}

struct Definition<'a> {
    engine: &'a Engine,
    statement: ClientStatement<PreparedStatement>,
}

impl Drop for Definition<'_> {
    fn drop(&mut self) {
        if let ClientStatement::SQL(statement) = &self.statement {
            self.engine.finalize_prepared_statement(statement);
        }
    }
}

struct Portal<'a> {
    definition: Rc<Definition<'a>>,
    schema: Option<RowSchema>,
    parameters: Produced<Vec<SQLParam>>,
    formats: Vec<FormatCode>,
    result: Option<SQLResult>,
    next: usize,
}

impl<'a> Protocol<'a> {
    pub(super) fn simple_query(&mut self) {
        self.statements.remove("");
        self.portals.remove("");
    }

    pub(super) fn completed(&mut self, engine: &Engine) {
        if engine.transaction_depth() == 0 {
            self.portals.clear();
        }
    }

    pub(super) fn message(
        &mut self,
        engine: &'a Engine,
        message: FrontendMessage,
        transport: &mut Transport,
    ) -> Result<(), ServerError> {
        let reply = match message {
            FrontendMessage::Parse(parse) => {
                self.parse(engine, parse)?;
                BackendMessage::ParseComplete
            }
            FrontendMessage::Bind(bind) => {
                self.bind(engine, bind)?;
                BackendMessage::BindComplete
            }
            FrontendMessage::Describe(describe) => self.describe(engine, describe, transport)?,
            FrontendMessage::Close(target) => {
                match target {
                    CloseTarget::Statement(name) => {
                        self.statements.remove(&name);
                    }
                    CloseTarget::Portal(name) => {
                        self.portals.remove(&name);
                    }
                }
                BackendMessage::CloseComplete
            }
            FrontendMessage::Execute(Execute { portal, max_rows }) => {
                let bound = self
                    .portals
                    .get_mut(&portal)
                    .ok_or_else(|| missing_portal(&portal))?;
                bound.execute(engine, max_rows, transport)?
            }
            _ => return Err(error("08P01", "unexpected frontend message").into()),
        };
        results::send_notices(transport, engine.take_sql_notices())?;
        transport.send(&reply)
    }

    fn parse(&mut self, engine: &'a Engine, parse: Parse) -> Result<(), SQLError> {
        if parse.statement.is_empty() {
            self.statements.remove("");
        } else if self.statements.contains_key(&parse.statement) {
            return Err(statement_error("42P05", &parse.statement, "already exists"));
        }
        let types = parse
            .parameter_type_oids
            .into_iter()
            .map(|oid| {
                if oid == 0 || oid == ExpressionPseudoType::Unknown as u32 {
                    return Ok(ColumnType::Named(
                        ExpressionPseudoType::Unknown.name().into(),
                    ));
                }
                type_by_oid_with_control(
                    oid,
                    Some(&EngineValueCatalog(engine)),
                    &ProductionControl::uncontrolled(),
                )?
                .into_uncontrolled()
                .map_err(|_| SQLError::Internal("ordinary parameter type owner".into()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let statement = engine.prepare_client_statement(&parse.query, &types)?;
        if matches!(statement, ClientStatement::Copy(_)) && !types.is_empty() {
            return Err(error("42P02", "COPY does not accept external parameters"));
        }
        self.statements
            .insert(parse.statement, Rc::new(Definition { engine, statement }));
        Ok(())
    }

    fn lookup(&self, name: &str) -> Result<&Rc<Definition<'a>>, SQLError> {
        self.statements
            .get(name)
            .ok_or_else(|| statement_error("26000", name, "does not exist"))
    }

    fn bind(&mut self, engine: &Engine, bind: Bind) -> Result<(), SQLError> {
        let definition = Rc::clone(self.lookup(&bind.statement)?);
        if bind.portal.is_empty() {
            self.portals.remove("");
        } else if self.portals.contains_key(&bind.portal) {
            return Err(error(
                "42P03",
                format!("cursor \"{}\" already exists", bind.portal),
            ));
        }
        let input = bind
            .resolved_parameter_formats()
            .map_err(|e| error("08P01", e.to_string()))?;
        let (parameters, schema) = match &definition.statement {
            ClientStatement::Copy(_) => {
                if !bind.parameters.is_empty() {
                    return Err(error("08P01", "COPY requires zero bind parameters"));
                }
                (
                    ProductionControl::uncontrolled().finish(Vec::new(), None)?,
                    None,
                )
            }
            ClientStatement::SQL(statement) => {
                let parameters = engine.bind_prepared_input(
                    statement,
                    bind.parameters.len(),
                    |types, control| {
                        let mut params = ProductionVec::new(*control);
                        for ((field, format), ty) in bind.parameters.iter().zip(input).zip(types) {
                            let ty = ty.as_ref().ok_or_else(|| {
                                error(
                                    "42P18",
                                    format!(
                                        "could not determine data type of parameter ${}",
                                        params.len() + 1
                                    ),
                                )
                            })?;
                            let value = match format {
                                FormatCode::Text => {
                                    let text = field
                                        .as_deref()
                                        .map(std::str::from_utf8)
                                        .transpose()
                                        .map_err(|_| {
                                            error(
                                                "22021",
                                                "invalid byte sequence for encoding \"UTF8\"",
                                            )
                                        })?;
                                    read_postgres_text_with_control(text, ty, engine, control)?
                                }
                                FormatCode::Binary => read_postgres_binary_with_control(
                                    field.as_deref(),
                                    ty,
                                    engine,
                                    control,
                                )?,
                            };
                            params.push_produced(SQLParam::typed_scalar_with_control(
                                value,
                                ty.clone_with_control(control)?,
                                control,
                            )?)?;
                        }
                        Ok(params.finish()?)
                    },
                )?;
                let schema = engine.describe_prepared_statement(statement)?.result_schema;
                (parameters, schema)
            }
        };
        let formats = bind
            .resolved_result_formats(schema.as_ref().map_or(0, |s| s.columns().len()))
            .map_err(|e| error("08P01", e.to_string()))?;
        self.portals.insert(
            bind.portal,
            Portal {
                definition,
                schema,
                parameters,
                formats,
                result: None,
                next: 0,
            },
        );
        Ok(())
    }

    fn describe(
        &self,
        engine: &Engine,
        target: DescribeTarget,
        transport: &mut Transport,
    ) -> Result<BackendMessage, ServerError> {
        match target {
            DescribeTarget::Statement(name) => {
                let ClientStatement::SQL(statement) = &self.lookup(&name)?.statement else {
                    transport.send(&BackendMessage::ParameterDescription(Vec::new()))?;
                    return Ok(BackendMessage::NoData);
                };
                let desc = engine.describe_prepared_statement(statement)?;
                let types = desc
                    .parameter_types
                    .iter()
                    .map(|ty| ty.as_ref().map_or(0, |ty| pg_type_oid(ty) as u32))
                    .collect();
                transport.send(&BackendMessage::ParameterDescription(types))?;
                description(desc.result_schema.as_ref(), &[])
            }
            DescribeTarget::Portal(name) => {
                let portal = self
                    .portals
                    .get(&name)
                    .ok_or_else(|| missing_portal(&name))?;
                description(portal.schema.as_ref(), &portal.formats)
            }
        }
    }
}

fn description(
    schema: Option<&RowSchema>,
    formats: &[FormatCode],
) -> Result<BackendMessage, ServerError> {
    match schema {
        Some(schema) => Ok(BackendMessage::RowDescription(results::fields(
            schema.columns(),
            schema.column_types(),
            formats,
        )?)),
        None => Ok(BackendMessage::NoData),
    }
}

impl Portal<'_> {
    fn execute(
        &mut self,
        engine: &Engine,
        max_rows: i32,
        transport: &mut Transport,
    ) -> Result<BackendMessage, ServerError> {
        if self.result.is_none() {
            let result = match &self.definition.statement {
                ClientStatement::SQL(statement) => {
                    engine.execute_prepared_statement(statement, &self.parameters)?
                }
                ClientStatement::Copy(copy) => {
                    let count = crate::copy::transfer(transport, engine, copy)?;
                    let mut result = SQLResult::empty();
                    result.command_tag = Some(format!("COPY {count}"));
                    result
                }
            };
            results::send_notices(transport, engine.take_sql_notices())?;
            self.result = Some(result);
        }
        let result = self.result.as_ref().expect("executed portal");
        let count = usize::try_from(max_rows).unwrap_or(0);
        let end = if count == 0 {
            result.rows.len()
        } else {
            self.next.saturating_add(count).min(result.rows.len())
        };
        results::send_rows(transport, engine, result, &self.formats, self.next..end)?;
        let delivered = end - self.next;
        self.next = end;
        if count > 0 && delivered == count {
            Ok(BackendMessage::PortalSuspended)
        } else {
            Ok(results::completion(result))
        }
    }
}

fn error(state: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: state.into(),
        message: message.into(),
    }
}

fn missing_portal(name: &str) -> SQLError {
    error("34000", format!("portal \"{name}\" does not exist"))
}
