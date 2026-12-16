//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Incremental text and CSV input. Each record is decoded as soon as its terminator arrives.

use super::codec::{copy_data_error, copy_utf8, decode_record};
use super::{CopyFormat, CopyHeader, CopyInputField, CopyOptions};
use crate::SQLError;
use std::io::{ErrorKind, Read};
use uqa_core::memory::ProductionControl;

mod binary;
pub use binary::{BinaryCopyDecoder, BinaryCopyRecord};

/// Reads positional rows from a COPY source and keeps at most one encoded record between calls.
pub struct CopyDecoder<'a, 'c, R> {
    input: Input<'c, R>,
    options: &'a CopyOptions,
    columns: &'a [String],
    record: Vec<u8>,
    line: usize,
    ending: Option<LineEnding>,
}

/// A decoded input row and its original byte length, including quoting and embedded line breaks.
pub struct CopyInputRecord {
    pub fields: Vec<CopyInputField>,
    pub encoded_bytes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineEnding {
    LF,
    CR,
    CRLF,
}

impl<'a, 'c, R: Read> CopyDecoder<'a, 'c, R> {
    pub fn new(
        reader: R,
        options: &'a CopyOptions,
        columns: &'a [String],
        control: ProductionControl<'c>,
    ) -> Result<Self, SQLError> {
        if options.format == CopyFormat::Binary {
            return Err(SQLError::Unsupported(
                "binary COPY input requires a typed BinaryCopyDecoder".into(),
            ));
        }
        Ok(Self {
            input: Input::new(reader, control),
            options,
            columns,
            record: Vec::new(),
            line: 0,
            ending: None,
        })
    }

    /// Read and validate the next data row, consuming the header on the first call.
    pub fn read_row(&mut self) -> Result<Option<Vec<CopyInputField>>, SQLError> {
        Ok(self.read_input_record()?.map(|record| record.fields))
    }

    /// The encoded length excludes the terminating line break and the optional header record.
    pub fn read_input_record(&mut self) -> Result<Option<CopyInputRecord>, SQLError> {
        if self.line == 0 && self.options.header != CopyHeader::False {
            let has_header = self.read_record()?;
            if self.options.header == CopyHeader::Match {
                let header = self.fields()?;
                self.match_header(&header)?;
            } else {
                copy_utf8(&self.record)?;
            }
            if !has_header {
                return Ok(None);
            }
        }
        if !self.read_record()? {
            return Ok(None);
        }
        let row = self.fields()?;
        if row.len() > self.columns.len() {
            return Err(copy_data_error(
                "22P04",
                "extra data after last expected column",
                self.line,
            ));
        }
        if let Some(missing) = self.columns.get(row.len()) {
            return Err(copy_data_error(
                "22P04",
                format!("missing data for column \"{missing}\""),
                self.line,
            ));
        }
        Ok(Some(CopyInputRecord {
            fields: row,
            encoded_bytes: self.record.len(),
        }))
    }

    fn fields(&self) -> Result<Vec<CopyInputField>, SQLError> {
        decode_record(&self.record, self.options, self.columns.len(), self.line)
    }

    fn match_header(&self, fields: &[CopyInputField]) -> Result<(), SQLError> {
        if fields.len() != self.columns.len() {
            return Err(copy_data_error(
                "22P04",
                format!(
                    "wrong number of fields in header line: got {}, expected {}",
                    fields.len(),
                    self.columns.len()
                ),
                self.line,
            ));
        }
        for (index, (field, expected)) in fields.iter().zip(self.columns).enumerate() {
            if field.as_ref() != Some(expected) {
                let actual = field.as_ref().map_or_else(
                    || format!("null value (\"{}\")", self.options.null),
                    |value| format!("\"{value}\""),
                );
                return Err(copy_data_error("22P04", format!("column name mismatch in header line field {}: got {actual}, expected \"{expected}\"", index + 1), self.line));
            }
        }
        Ok(())
    }

    fn read_record(&mut self) -> Result<bool, SQLError> {
        self.line += 1;
        self.record.clear();
        let csv = self.options.format == CopyFormat::CSV;
        let mut quoted = false;
        while let Some(byte) = self.input.next()? {
            if csv {
                if quoted && byte == self.options.escape && byte != self.options.quote {
                    self.record.push(byte);
                    if let Some(next) = self.input.peek()? {
                        if next == self.options.escape || next == self.options.quote {
                            self.input.start += 1;
                            self.record.push(next);
                        }
                    }
                    continue;
                }
                if byte == self.options.quote {
                    quoted = !quoted;
                }
                if quoted
                    && byte
                        == if self.ending == Some(LineEnding::LF) {
                            b'\n'
                        } else {
                            b'\r'
                        }
                {
                    self.line += 1;
                }
            } else if byte == b'\\' {
                match self.input.next()? {
                    Some(b'.') => {
                        self.finish_marker()?;
                        return Ok(false);
                    }
                    escaped => {
                        self.record.push(byte);
                        self.record.extend(escaped);
                        continue;
                    }
                }
            }
            if !quoted && matches!(byte, b'\n' | b'\r') {
                self.finish_line(byte)?;
                return Ok(true);
            }
            self.record.push(byte);
        }
        Ok(!self.record.is_empty())
    }

    fn finish_line(&mut self, byte: u8) -> Result<(), SQLError> {
        let ending = if byte == b'\n' {
            LineEnding::LF
        } else if self.ending != Some(LineEnding::CR) && self.input.peek()? == Some(b'\n') {
            self.input.start += 1;
            LineEnding::CRLF
        } else {
            LineEnding::CR
        };
        if self.ending.is_some_and(|previous| previous != ending) {
            let kind = if self.options.format == CopyFormat::Text {
                "literal"
            } else {
                "unquoted"
            };
            let character = if byte == b'\r' {
                "carriage return"
            } else {
                "newline"
            };
            return Err(copy_data_error(
                "22P04",
                format!("{kind} {character} found in data"),
                self.line,
            ));
        }
        self.ending = Some(ending);
        Ok(())
    }

    fn finish_marker(&mut self) -> Result<(), SQLError> {
        let not_alone = || {
            copy_data_error(
                "22P04",
                "end-of-copy marker is not alone on its line",
                self.line,
            )
        };
        let wrong_style = || {
            copy_data_error(
                "22P04",
                "end-of-copy marker does not match previous newline style",
                self.line,
            )
        };
        let mut next = self.input.next()?;
        if self.ending == Some(LineEnding::CRLF) {
            match next {
                Some(b'\r') => next = self.input.next()?,
                Some(b'\n') => return Err(wrong_style()),
                _ => return Err(not_alone()),
            }
        }
        match next {
            Some(b'\r') if matches!(self.ending, Some(LineEnding::LF | LineEnding::CRLF)) => {
                return Err(wrong_style())
            }
            Some(b'\n') if self.ending == Some(LineEnding::CR) => return Err(wrong_style()),
            Some(b'\r' | b'\n') if self.record.is_empty() => (),
            _ => return Err(not_alone()),
        }
        // The frontend can still send data until CopyDone. Consume it without decoding another row.
        while self.input.peek()?.is_some() {
            self.input.start = self.input.end;
        }
        Ok(())
    }
}

struct Input<'c, R> {
    reader: R,
    buffer: [u8; 8192],
    start: usize,
    end: usize,
    eof: bool,
    control: ProductionControl<'c>,
}

impl<'c, R: Read> Input<'c, R> {
    fn new(reader: R, control: ProductionControl<'c>) -> Self {
        Self {
            reader,
            buffer: [0; 8192],
            start: 0,
            end: 0,
            eof: false,
            control,
        }
    }

    fn peek(&mut self) -> Result<Option<u8>, SQLError> {
        if self.start == self.end && !self.eof {
            self.refill()?;
        }
        Ok(self.buffer[..self.end].get(self.start).copied())
    }

    fn next(&mut self) -> Result<Option<u8>, SQLError> {
        let byte = self.peek()?;
        self.start += usize::from(byte.is_some());
        Ok(byte)
    }

    fn check(&self) -> Result<(), SQLError> {
        self.control.check()?;
        crate::expr::check_statement_cancellation()?;
        Ok(())
    }

    fn refill(&mut self) -> Result<(), SQLError> {
        loop {
            self.check()?;
            let read = self.reader.read(&mut self.buffer);
            let count = match read {
                Ok(n) if n <= self.buffer.len() => n,
                Ok(_) => {
                    return Err(read_error(std::io::Error::other(
                        "reader returned a count larger than its buffer",
                    )))
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(read_error(error)),
            };
            self.check()?;
            self.start = 0;
            self.end = count;
            self.eof = count == 0;
            return Ok(());
        }
    }
}

fn read_error(error: std::io::Error) -> SQLError {
    SQLError::Routine {
        sqlstate: "58030".into(),
        message: format!("read COPY FROM stream: {error}"),
    }
}

#[cfg(test)]
mod tests;
