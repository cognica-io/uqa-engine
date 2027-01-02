//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Token scanning borrows input and validates escapes without decoder scratch.

use super::{work::Work, JSONReader, JSONStringError, JSONStringPolicy, JsonSyntaxKind};

/// Maximum uninterrupted span of input while lexing a token.
pub(super) const CHECKPOINT_BYTES: usize = 4096;

const HIGH_SURROGATE: std::ops::RangeInclusive<u16> = 0xD800..=0xDBFF;
const LOW_SURROGATE: std::ops::RangeInclusive<u16> = 0xDC00..=0xDFFF;

/// Inspect eight bytes at a time without reading across a work checkpoint.
/// Subtracting a repeated bound sets a high bit at a byte below that bound
/// (exclude original high bits). A borrow can flag another byte only if a
/// match already exists in this word. Resolve that word in input order, so
/// neither borrow propagation nor machine byte order affects the offset.
pub(super) fn string_marker_offset(input: &[u8]) -> Option<usize> {
    const WIDTH: usize = size_of::<u64>();
    const ONES: u64 = u64::from_ne_bytes([1; WIDTH]);
    const HIGH_BITS: u64 = ONES << 7;
    const SPACE: u8 = b' ';
    let marker = |&byte: &u8| byte < SPACE || matches!(byte, b'"' | b'\\');
    let (words, tail) = input.as_chunks::<WIDTH>();
    for (index, bytes) in words.iter().enumerate() {
        let word = u64::from_ne_bytes(*bytes);
        let quotes = word ^ u64::from_ne_bytes([b'"'; WIDTH]);
        let escapes = word ^ u64::from_ne_bytes([b'\\'; WIDTH]);
        let matches = (word.wrapping_sub(u64::from_ne_bytes([SPACE; WIDTH])) & !word)
            | (quotes.wrapping_sub(ONES) & !quotes)
            | (escapes.wrapping_sub(ONES) & !escapes);
        if matches & HIGH_BITS != 0 {
            return bytes.iter().position(marker).map(|i| index * WIDTH + i);
        }
    }
    tail.iter()
        .position(marker)
        .map(|i| words.len() * WIDTH + i)
}

impl<'a> JSONReader<'a, '_> {
    pub(super) fn peek(&self) -> Option<u8> {
        self.input.get(self.position).copied()
    }

    pub(super) async fn advance<W: Work>(&mut self, work: &mut W) -> Result<(), W::Error> {
        if self.peek() == Some(b'\n') {
            self.line += 1;
            self.line_start = self.position + 1;
        }
        self.position += 1;
        self.check_progress(work).await
    }

    async fn check_progress<W: Work>(&self, work: &mut W) -> Result<(), W::Error> {
        if self.position.is_multiple_of(CHECKPOINT_BYTES) {
            self.check()?;
            work.checkpoint().await?;
        }
        Ok(())
    }

    pub(super) async fn skip_whitespace<W: Work>(&mut self, work: &mut W) -> Result<(), W::Error> {
        while self
            .peek()
            .is_some_and(|byte| matches!(byte, b' ' | b'\n' | b'\r' | b'\t'))
        {
            self.advance(work).await?;
        }
        self.token_start = self.position();
        Ok(())
    }

    pub(super) async fn keyword<W: Work>(
        &mut self,
        keyword: &[u8],
        work: &mut W,
    ) -> Result<(), W::Error> {
        for &byte in keyword {
            if self.peek() != Some(byte) {
                let kind = if self.peek().is_none() {
                    JsonSyntaxKind::EndOfValue
                } else {
                    JsonSyntaxKind::ExpectedIdentifier
                };
                return Err(self.reject(kind, true).into());
            }
            self.advance(work).await?;
        }
        Ok(())
    }

    /// Ordinary string bytes cannot contain a newline or change the escape
    /// state. Stop at exactly the same input boundaries as single-byte reads,
    /// including when the boundary splits a multibyte UTF-8 character.
    async fn string_marker<W: Work>(&mut self, work: &mut W) -> Result<Option<u8>, W::Error> {
        while self.position < self.input.len() {
            let bytes = &self.input[self.position..];
            let remaining = CHECKPOINT_BYTES - self.position % CHECKPOINT_BYTES;
            let chunk = &bytes[..bytes.len().min(remaining)];
            if let Some(index) = string_marker_offset(chunk) {
                self.position += index;
                return Ok(Some(chunk[index]));
            }
            self.position += chunk.len();
            self.check_progress(work).await?;
        }
        Ok(None)
    }

    pub(super) async fn string<W: Work>(
        &mut self,
        work: &mut W,
        ignored_escapes: bool,
    ) -> Result<&'a [u8], W::Error> {
        let start = self.position;
        self.advance(work).await?;
        while let Some(byte) = self.string_marker(work).await? {
            if ignored_escapes && byte <= 31 {
                self.string_error = Some(JSONStringError::Control(self.position));
                return Err(self.reject(JsonSyntaxKind::ControlCharacter, false).into());
            }
            self.advance(work).await?;
            match byte {
                b'"' => {
                    let encoded = &self.input[start..self.position];
                    if !ignored_escapes && !self.validated_utf8 {
                        let contents = &encoded[1..encoded.len() - 1];
                        if let Some(invalid) = invalid_utf8(contents, work).await? {
                            let mut position = self.position();
                            position.byte_offset = start + invalid + 2;
                            position.column -=
                                decoded_suffix_length(&contents[invalid..], work).await?;
                            return Err(self
                                .reject_at(JsonSyntaxKind::InvalidUnicode, position)
                                .into());
                        }
                    }
                    return Ok(encoded);
                }
                b'\\' => match self.peek() {
                    Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {
                        self.advance(work).await?;
                    }
                    Some(b'u') => {
                        self.advance(work).await?;
                        let unit = self.hex_quad(work).await?;
                        if ignored_escapes {
                            continue;
                        }
                        match unit {
                            0 if self.string_policy == JSONStringPolicy::NulFreeText => {
                                self.string_error = Some(JSONStringError::Nul);
                                return Err(self
                                    .reject(JsonSyntaxKind::InvalidUnicode, false)
                                    .into());
                            }
                            code if HIGH_SURROGATE.contains(&code) => {
                                for expected in [b'\\', b'u'] {
                                    if self.peek() != Some(expected) {
                                        let kind = if self.peek().is_none() {
                                            JsonSyntaxKind::EndOfString
                                        } else {
                                            JsonSyntaxKind::IncompleteSurrogate
                                        };
                                        return Err(self.reject(kind, true).into());
                                    }
                                    self.advance(work).await?;
                                }
                                let next = self.hex_quad(work).await?;
                                if !LOW_SURROGATE.contains(&next) {
                                    if HIGH_SURROGATE.contains(&next) {
                                        self.string_error =
                                            Some(JSONStringError::RepeatedHighSurrogate);
                                    }
                                    return Err(self
                                        .reject(JsonSyntaxKind::InvalidSurrogate, false)
                                        .into());
                                }
                            }
                            code if LOW_SURROGATE.contains(&code) => {
                                return Err(self
                                    .reject(JsonSyntaxKind::InvalidSurrogate, false)
                                    .into())
                            }
                            _ => {}
                        }
                    }
                    None => return Err(self.reject(JsonSyntaxKind::EndOfString, false).into()),
                    _ => {
                        self.string_error = Some(JSONStringError::Escape(self.position));
                        return Err(self.reject(JsonSyntaxKind::InvalidEscape, true).into());
                    }
                },
                0..=31 => {
                    self.string_error = Some(JSONStringError::Control(self.position - 1));
                    return Err(self.reject(JsonSyntaxKind::ControlCharacter, false).into());
                }
                _ => unreachable!("a string marker is a quote, escape or control byte"),
            }
        }
        Err(self.reject(JsonSyntaxKind::EndOfString, false).into())
    }

    async fn hex_quad<W: Work>(&mut self, work: &mut W) -> Result<u16, W::Error> {
        let mut result = 0;
        let mut invalid = None;
        for _ in 0..4 {
            let Some(byte) = self.peek() else {
                self.string_error = invalid;
                return Err(self.reject(JsonSyntaxKind::EndOfString, false).into());
            };
            let digit = match byte {
                byte @ b'0'..=b'9' => byte - b'0',
                byte @ b'a'..=b'f' => byte - b'a' + 10,
                byte @ b'A'..=b'F' => byte - b'A' + 10,
                _ => {
                    invalid.get_or_insert(JSONStringError::HexDigit(self.position));
                    0
                }
            };
            result = (result << 4) | u16::from(digit);
            self.advance(work).await?;
        }
        if invalid.is_some() {
            self.string_error = invalid;
            return Err(self.reject(JsonSyntaxKind::InvalidEscape, false).into());
        }
        Ok(result)
    }

    pub(super) async fn number<W: Work>(&mut self, work: &mut W) -> Result<&'a [u8], W::Error> {
        self.number_with_policy(work, false).await
    }

    pub(super) async fn number_with_policy<W: Work>(
        &mut self,
        work: &mut W,
        raw: bool,
    ) -> Result<&'a [u8], W::Error> {
        let start = self.position;
        if self.peek() == Some(b'-') {
            self.advance(work).await?;
        }
        match self.peek() {
            Some(b'0') => {
                self.advance(work).await?;
                if self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                    return Err(self.reject(JsonSyntaxKind::InvalidNumber, true).into());
                }
            }
            Some(b'1'..=b'9') => self.digits(work, raw).await?,
            None => return Err(self.reject(number_eof(raw), false).into()),
            _ => {
                self.advance(work).await?;
                return Err(self.reject(JsonSyntaxKind::InvalidNumber, false).into());
            }
        }
        if self.peek() == Some(b'.') {
            self.advance(work).await?;
            self.digits(work, raw).await?;
        }
        if self.peek().is_some_and(|byte| matches!(byte, b'e' | b'E')) {
            self.advance(work).await?;
            if self.peek().is_some_and(|byte| matches!(byte, b'+' | b'-')) {
                self.advance(work).await?;
            }
            match self.peek() {
                Some(b'0'..=b'9') => self.digits(work, raw).await?,
                Some(_) => {
                    self.advance(work).await?;
                    return Err(self.reject(JsonSyntaxKind::InvalidNumber, false).into());
                }
                None => return Err(self.reject(number_eof(raw), false).into()),
            }
        }
        Ok(&self.input[start..self.position])
    }

    async fn digits<W: Work>(&mut self, work: &mut W, raw: bool) -> Result<(), W::Error> {
        let start = self.position;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.advance(work).await?;
        }
        if self.position == start {
            let kind = if self.peek().is_none() {
                number_eof(raw)
            } else {
                JsonSyntaxKind::InvalidNumber
            };
            return Err(self.reject(kind, true).into());
        }
        Ok(())
    }
}

fn number_eof(raw: bool) -> JsonSyntaxKind {
    if raw {
        JsonSyntaxKind::InvalidNumber
    } else {
        JsonSyntaxKind::EndOfValue
    }
}

async fn invalid_utf8<W: Work>(mut bytes: &[u8], work: &mut W) -> Result<Option<usize>, W::Error> {
    let mut offset = 0;
    while !bytes.is_empty() {
        work.checkpoint().await?;
        let length = bytes.len().min(CHECKPOINT_BYTES);
        let consumed = match std::str::from_utf8(&bytes[..length]) {
            Ok(_) => length,
            Err(error) if error.error_len().is_none() && length < bytes.len() => {
                error.valid_up_to()
            }
            Err(error) => return Ok(Some(offset + error.valid_up_to())),
        };
        offset += consumed;
        bytes = &bytes[consumed..];
    }
    Ok(None)
}

// The public JSON diagnostic counts bytes of decoded string content back from
// the closing quote. The original invalid input offset is retained separately.
async fn decoded_suffix_length<W: Work>(bytes: &[u8], work: &mut W) -> Result<usize, W::Error> {
    let mut offset = 0;
    let mut length = 0;
    while offset < bytes.len() {
        work.checkpoint().await?;
        let window_end = offset.saturating_add(CHECKPOINT_BYTES).min(bytes.len());
        while offset < window_end {
            let byte = bytes[offset];
            offset += 1;
            length += if byte == b'\\' {
                super::string::escaped_character(bytes, &mut offset)
                    .expect("validated JSON escape")
                    .len_utf8()
            } else {
                1
            };
        }
    }
    Ok(length)
}
