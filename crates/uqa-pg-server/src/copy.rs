//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bridge complete frontend messages to the ordinary COPY stream. Client
//! input can split a row at any byte. Output keeps each row in one message.
use crate::{connection::is_read_timeout, transport::Transport, ServerError};
use std::io::{self, Cursor, Read, Write};
use uqa_engine::Engine;
use uqa_pg_wire::{BackendMessage, CopyResponse, FormatCode, FrontendMessage};
use uqa_sql::copy::{CopyDirection, CopyEvent, CopyFormat, CopyStatement, CopyStream};
use uqa_sql::SQLError;

pub(super) fn transfer(
    transport: &mut Transport,
    engine: &Engine,
    statement: &CopyStatement,
) -> Result<u64, ServerError> {
    let mut client = Client {
        transport,
        input: Cursor::new(Vec::new()),
        response: None,
        output: Vec::new(),
        failure: None,
    };
    let result = engine.copy_stream(statement, &mut client);
    if let Some(error) = client.failure {
        return Err(error);
    }
    let count = result?;
    if statement.direction == CopyDirection::To {
        client.transport.send(&BackendMessage::CopyDone)?;
    }
    Ok(count)
}

struct Client<'a> {
    transport: &'a mut Transport,
    input: Cursor<Vec<u8>>,
    response: Option<CopyResponse>,
    output: Vec<u8>,
    failure: Option<ServerError>,
}

impl Client<'_> {
    fn failed(&mut self, error: ServerError) -> io::Error {
        self.failure = Some(error);
        io::Error::other("COPY connection failed")
    }

    fn send(&mut self, message: &BackendMessage) -> io::Result<()> {
        self.transport
            .send(message)
            .map_err(|error| self.failed(error))
    }

    fn protocol_error(&mut self, state: &str, message: String) -> io::Error {
        self.failed(
            SQLError::Routine {
                sqlstate: state.into(),
                message,
            }
            .into(),
        )
    }
}

impl CopyStream for Client<'_> {
    fn event(&mut self, event: CopyEvent) -> Result<(), SQLError> {
        let result = match event {
            CopyEvent::Begin {
                direction,
                format,
                columns,
            } => {
                let code = if format == CopyFormat::Binary {
                    FormatCode::Binary
                } else {
                    FormatCode::Text
                };
                let response = CopyResponse {
                    overall_format: code,
                    column_formats: vec![code; columns],
                };
                match direction {
                    CopyDirection::From => {
                        // Wait for the decoder to select all receive functions before inviting data.
                        self.response = Some(response);
                        Ok(())
                    }
                    CopyDirection::To => self.send(&BackendMessage::CopyOutResponse(response)),
                }
            }
            CopyEvent::Record => self.flush(),
        };
        result.map_err(|error| SQLError::Internal(error.to_string()))
    }
}

impl Read for Client<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if let Some(response) = self.response.take() {
            self.send(&BackendMessage::CopyInResponse(response))?;
        }
        loop {
            let read = self.input.read(buf)?;
            if read != 0 {
                return Ok(read);
            }
            match self.transport.frontend() {
                Ok(Some(FrontendMessage::CopyData(bytes))) => self.input = Cursor::new(bytes),
                Ok(Some(FrontendMessage::CopyDone)) => return Ok(0),
                Ok(Some(FrontendMessage::CopyFail(message))) => {
                    return Err(
                        self.protocol_error("57014", format!("COPY from stdin failed: {message}"))
                    )
                }
                Ok(Some(FrontendMessage::Flush | FrontendMessage::Sync)) => {}
                Ok(Some(FrontendMessage::Terminate) | None) => {
                    return Err(self.failed(io::Error::from(io::ErrorKind::UnexpectedEof).into()))
                }
                Ok(Some(_)) => {
                    return Err(self.protocol_error(
                        "08P01",
                        "unexpected message during COPY from stdin".into(),
                    ))
                }
                // The SQL reader checks cancellation before resuming an interrupted read.
                Err(error) if is_read_timeout(&error) => {
                    return Err(io::ErrorKind::Interrupted.into())
                }
                Err(error) => return Err(self.failed(error)),
            }
        }
    }
}

impl Write for Client<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.output
            .try_reserve(bytes.len())
            .map_err(io::Error::other)?;
        self.output.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.output.is_empty() {
            return Ok(());
        }
        let bytes = std::mem::take(&mut self.output);
        self.send(&BackendMessage::CopyData(bytes))
    }
}
