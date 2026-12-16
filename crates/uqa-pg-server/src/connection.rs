//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::collections::BTreeMap;
use std::io;
use std::net::TcpStream;
use std::sync::atomic::Ordering;

use uqa_engine::{ClientSessionSource, Engine};
use uqa_pg_wire::{
    decode_startup_with_max, Authentication, BackendKeyData, BackendMessage, CancelKey,
    ErrorOrNotice, FrontendMessage, NoticeSeverity, NotificationResponse, ProtocolVersion,
    StartupFrame, StartupMessage, TransactionStatus,
};
use uqa_sql::SQLError;

use crate::results::{send_notices, send_result, sql_error};
use crate::server::{Client, ServerConfig, Shared};
use crate::startup::{self, reported_parameters};
use crate::transport::Transport;
use crate::ServerError;

struct Session<'a> {
    registration: ClientRegistration<'a>,
    engine: Engine,
    reported: BTreeMap<String, String>,
}

struct ClientRegistration<'a> {
    shared: &'a Shared,
    process_id: i32,
}

impl<'a> ClientRegistration<'a> {
    fn new(shared: &'a Shared, process_id: i32, client: Client) -> Self {
        shared.clients.lock().insert(process_id, client);
        Self { shared, process_id }
    }

    fn begin_execution(&self) -> io::Result<()> {
        let mut clients = self.shared.clients.lock();
        if self.shared.stopping.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "server is stopping",
            ));
        }
        let client = clients
            .get_mut(&self.process_id)
            .expect("registered session");
        client.cancellation.reset();
        client.executing = true;
        Ok(())
    }

    fn end_execution(&self) {
        let mut clients = self.shared.clients.lock();
        let client = clients
            .get_mut(&self.process_id)
            .expect("registered session");
        client.executing = false;
        client.cancellation.reset();
    }
}

impl Drop for ClientRegistration<'_> {
    fn drop(&mut self) {
        if let Some(client) = self.shared.clients.lock().remove(&self.process_id) {
            client.cancellation.reset();
        }
    }
}

pub(crate) fn serve(
    socket: TcpStream,
    database: &ClientSessionSource,
    config: &ServerConfig,
    shared: &Shared,
) -> Result<(), ServerError> {
    let mut transport = Transport::new(socket, config.max_message_bytes);
    let result = run_connection(&mut transport, database, config, shared);
    if let Err(ServerError::Protocol(error)) = &result {
        let mut response = ErrorOrNotice::error("08P01", error.to_string());
        response.severity = NoticeSeverity::Fatal;
        let _ = transport.send(&BackendMessage::ErrorResponse(response));
    }
    result
}

fn run_connection(
    transport: &mut Transport,
    database: &ClientSessionSource,
    config: &ServerConfig,
    shared: &Shared,
) -> Result<(), ServerError> {
    let Some(mut session) = startup(transport, database, config, shared)? else {
        return Ok(());
    };
    let mut protocol = crate::extended::Protocol::default();
    loop {
        let message = match transport.frontend() {
            Ok(Some(message)) => message,
            Ok(None) => return Ok(()),
            Err(error) if is_read_timeout(&error) => {
                if let Some(termination) = session.engine.session_termination() {
                    return terminate(transport, &termination);
                }
                send_notifications(transport, &session.engine)?;
                continue;
            }
            Err(error) => return Err(error),
        };
        if matches!(message, FrontendMessage::Terminate) {
            return Ok(());
        }
        if let Some(termination) = session.engine.session_termination() {
            return terminate(transport, &termination);
        }
        if protocol.discarding && !matches!(message, FrontendMessage::Sync) {
            continue;
        }
        match message {
            FrontendMessage::Query(query) => {
                protocol.simple_query();
                execute_query(transport, &session.registration, &session.engine, &query)?;
                protocol.completed(&session.engine);
                report(transport, &session.engine, &mut session.reported)?;
            }
            FrontendMessage::Sync => {
                protocol.discarding = false;
                session.registration.begin_execution()?;
                let result = session.engine.sync_extended_query();
                session.registration.end_execution();
                send_notices(transport, session.engine.take_sql_notices())?;
                if let Err(error) = result {
                    transport.send(&BackendMessage::ErrorResponse(sql_error(&error)))?;
                }
                protocol.completed(&session.engine);
                report(transport, &session.engine, &mut session.reported)?;
            }
            // Remaining COPY input can already be in flight after a failed command.
            FrontendMessage::Flush
            | FrontendMessage::CopyData(_)
            | FrontendMessage::CopyDone
            | FrontendMessage::CopyFail(_) => {}
            _ => {
                session.registration.begin_execution()?;
                let mut delivery_error = None;
                let result = session.engine.extended_query_message(|| {
                    delivery(
                        protocol.message(&session.engine, message, transport),
                        &mut delivery_error,
                    )
                });
                session.registration.end_execution();
                if let Some(error) = delivery_error {
                    return Err(error);
                }
                protocol.completed(&session.engine);
                send_notices(transport, session.engine.take_sql_notices())?;
                if let Err(error) = result {
                    transport.send(&BackendMessage::ErrorResponse(sql_error(&error)))?;
                    protocol.discarding = true;
                }
            }
        }
        if let Some(termination) = session.engine.session_termination() {
            return terminate(transport, &termination);
        }
    }
}

fn startup<'a>(
    transport: &mut Transport,
    database: &ClientSessionSource,
    config: &ServerConfig,
    shared: &'a Shared,
) -> Result<Option<Session<'a>>, ServerError> {
    loop {
        let startup = match transport
            .read(|bytes| decode_startup_with_max(bytes, config.max_message_bytes))
        {
            Ok(Some(startup)) => startup,
            Ok(None) => return Ok(None),
            Err(error) if is_read_timeout(&error) => continue,
            Err(error) => return Err(error),
        };
        match startup {
            StartupFrame::SSLRequest | StartupFrame::GSSEncRequest => {
                transport.reject_encryption()?;
            }
            StartupFrame::CancelRequest {
                process_id,
                secret_key,
            } => {
                let clients = shared.clients.lock();
                if let Some(client) = clients.get(&process_id) {
                    if client.executing && client.secret == secret_key {
                        client.cancellation.cancel();
                    }
                }
                return Ok(None);
            }
            StartupFrame::Startup(startup) => {
                let negotiation = startup.negotiate_with_max(config.max_protocol_version, &[])?;
                transport.version = negotiation.negotiated_version;
                if let Some(response) = negotiation.response() {
                    transport.send(&response)?;
                }
                return accept_client(transport, database, shared, &startup);
            }
        }
    }
}

fn accept_client<'a>(
    transport: &mut Transport,
    database: &ClientSessionSource,
    shared: &'a Shared,
    startup: &StartupMessage,
) -> Result<Option<Session<'a>>, ServerError> {
    let user = startup.user().unwrap_or_default();
    if user.is_empty() {
        return fatal(
            transport,
            ErrorOrNotice::error(
                "28000",
                "no PostgreSQL user name specified in startup packet",
            ),
        );
    }
    transport.send(&BackendMessage::Authentication(Authentication::Ok))?;
    let database_name = startup
        .database()
        .filter(|name| !name.is_empty())
        .unwrap_or(user);
    let connection = uqa_engine::ClientConnection {
        peer: uqa_engine::ClientPeer::TCP {
            peer: transport.peer_addr()?,
            hostname: None,
        },
        ..Default::default()
    };
    let login = match database.prepare_login(user, database_name, connection, || {
        startup::parameters(startup)
    }) {
        Ok(login) => login,
        Err(error) => return fatal(transport, sql_error(&error)),
    };
    send_notices(transport, login.take_sql_notices())?;
    let mut reported = BTreeMap::new();
    send_parameters(transport, &mut reported, |name| login.show_variable(name))?;
    let process_id = login.backend_process_id();
    let mut secret = vec![
        0;
        if transport.version >= ProtocolVersion::V3_2 {
            32
        } else {
            4
        }
    ];
    getrandom::fill(&mut secret).map_err(|error| io::Error::other(error.to_string()))?;
    let secret = CancelKey::new(secret)?;
    let registration = ClientRegistration::new(
        shared,
        process_id,
        Client {
            secret: secret.clone(),
            cancellation: login.cancellation_token(),
            executing: false,
        },
    );
    registration.begin_execution()?;
    transport.send(&BackendMessage::BackendKeyData(BackendKeyData {
        process_id,
        secret_key: secret,
    }))?;
    let outcome = login.finish();
    registration.end_execution();
    let engine = match outcome {
        Ok(engine) => engine,
        Err(failure) => {
            send_notices(transport, failure.notices)?;
            return fatal(transport, sql_error(&failure.error));
        }
    };
    send_notices(transport, engine.take_sql_notices())?;
    send_parameters(transport, &mut reported, |name| engine.show_variable(name))?;
    ready(transport, &engine)?;
    Ok(Some(Session {
        registration,
        engine,
        reported,
    }))
}

/// Report a session timeout's termination at `FATAL`, after which the connection closes, as a terminated backend does.
fn terminate(transport: &mut Transport, termination: &SQLError) -> Result<(), ServerError> {
    let mut error = sql_error(termination);
    error.severity = NoticeSeverity::Fatal;
    transport.send(&BackendMessage::ErrorResponse(error))?;
    Ok(())
}

fn fatal<T>(transport: &mut Transport, mut error: ErrorOrNotice) -> Result<Option<T>, ServerError> {
    error.severity = NoticeSeverity::Fatal;
    transport.send(&BackendMessage::ErrorResponse(error))?;
    Ok(None)
}

fn delivery<T>(
    result: Result<T, ServerError>,
    failure: &mut Option<ServerError>,
) -> Result<T, SQLError> {
    match result {
        Ok(value) => Ok(value),
        Err(ServerError::SQL(error)) => Err(error),
        Err(error) => {
            *failure = Some(error);
            Err(SQLError::Internal(
                "PostgreSQL result delivery failed".into(),
            ))
        }
    }
}

struct QueryClient<'a> {
    transport: &'a mut Transport,
    engine: &'a Engine,
    failure: Option<ServerError>,
}

impl uqa_engine::ClientQueryReceiver for QueryClient<'_> {
    fn result(&mut self, result: &uqa_sql::SQLResult) -> Result<(), SQLError> {
        delivery(
            send_notices(self.transport, self.engine.take_sql_notices())
                .and_then(|()| send_result(self.transport, self.engine, result)),
            &mut self.failure,
        )
    }

    fn copy(&mut self, statement: &uqa_sql::copy::CopyStatement) -> Result<u64, SQLError> {
        delivery(
            crate::copy::transfer(self.transport, self.engine, statement),
            &mut self.failure,
        )
    }
}

fn execute_query(
    transport: &mut Transport,
    registration: &ClientRegistration<'_>,
    engine: &Engine,
    query: &str,
) -> Result<(), ServerError> {
    registration.begin_execution()?;
    let mut client = QueryClient {
        transport,
        engine,
        failure: None,
    };
    let result = engine.sql_client_query(query, &mut client);
    registration.end_execution();
    if let Some(error) = client.failure {
        return Err(error);
    }
    send_notices(transport, engine.take_sql_notices())?;
    if engine.session_termination().is_none() {
        if let Err(error) = result {
            transport.send(&BackendMessage::ErrorResponse(sql_error(&error)))?;
        }
    }
    Ok(())
}

fn report(
    transport: &mut Transport,
    engine: &Engine,
    reported: &mut BTreeMap<String, String>,
) -> Result<(), ServerError> {
    if engine.session_termination().is_some() {
        return Ok(());
    }
    send_parameters(transport, reported, |name| engine.show_variable(name))?;
    send_notifications(transport, engine)?;
    ready(transport, engine)
}

fn send_parameters(
    transport: &mut Transport,
    reported: &mut BTreeMap<String, String>,
    show: impl Fn(&str) -> Result<String, SQLError>,
) -> Result<(), ServerError> {
    for name in reported_parameters() {
        let value = show(name)?;
        if reported.get(name) != Some(&value) {
            transport.send(&BackendMessage::ParameterStatus {
                name: name.into(),
                value: value.clone(),
            })?;
            reported.insert(name.into(), value);
        }
    }
    Ok(())
}

fn send_notifications(transport: &mut Transport, engine: &Engine) -> Result<(), ServerError> {
    engine.poll_sql_notifications()?;
    for notification in engine.take_sql_notifications() {
        transport.send(&BackendMessage::NotificationResponse(
            NotificationResponse {
                process_id: notification.process_id,
                channel: notification.channel,
                payload: notification.payload,
            },
        ))?;
    }
    Ok(())
}

fn ready(transport: &mut Transport, engine: &Engine) -> Result<(), ServerError> {
    let status = if engine.transaction_failed() {
        TransactionStatus::Failed
    } else if engine.transaction_depth() != 0 {
        TransactionStatus::InTransaction
    } else {
        TransactionStatus::Idle
    };
    transport.send(&BackendMessage::ReadyForQuery(status))
}

pub(super) fn is_read_timeout(error: &ServerError) -> bool {
    matches!(error, ServerError::IO(error) if matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock))
}
