//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed JSON events share one grammar without choosing a numeric or object representation.

use crate::{
    memory::{Budgeted, BudgetedSmallVec, MemoryBudget, MemoryError, ProductionControl},
    CancellationToken, QueryCancelled,
};

/// Initial recursion allowance for formats decoded like `serde_json`. The
/// decoder consumes a level before entering an array or object and rejects
/// a zero remainder. Scalar values do not consume a level.
pub const SERDE_RECURSION_LIMIT: usize = 128;

/// Maximum simultaneous open containers in an ordinary `serde_json` value.
pub const SERDE_CONTAINER_LIMIT: usize = SERDE_RECURSION_LIMIT - 1;

mod diagnostics;
mod document;
pub use document::{JsonDocument, JsonValue, JsonValueKind};
mod input;
mod lexical;
pub use diagnostics::{JsonPosition, JsonSyntaxError, JsonSyntaxKind};
pub use input::{JsonDiagnostic, JsonInputError, JsonMessageFormat};
mod numbers;
pub use numbers::{
    copy_json_number_with_control, copy_json_number_with_work, parse_json_integer, IntegerToken,
};
mod object;
mod raw;
pub use raw::validate_raw_json_text;
mod string;
mod typed;
mod value;
pub use value::{
    observe_json_text, observe_json_text_with_control, observe_json_value, read_json_number_text,
    read_json_unsigned, JSONScalarProtocol, JsonFieldProjection, JsonValueObservation, ScalarKind,
};
mod work;
pub use object::JsonObjectProjection;
use work::Work;
pub use work::Work as JSONReadWork;

pub use string::{
    decode_json_string, decode_json_string_from, decode_json_string_with_control,
    decode_json_string_with_work,
};

#[derive(Debug, thiserror::Error)]
pub enum JSONReadError {
    #[error("invalid JSON text")]
    InvalidJSON,
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Cancelled(#[from] QueryCancelled),
    /// Valid JSON whose recognized tagged value carrier violates its format.
    #[error("malformed {kind} value: {reason}")]
    Malformed { kind: &'static str, reason: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JSONToken<'a, N = &'a str> {
    Null,
    Bool(bool),
    Number(N),
    /// The validated token includes its quotes and escapes.
    String(&'a [u8]),
    Key(&'a [u8]),
    StartArray,
    EndArray,
    StartObject,
    EndObject,
}

#[derive(Debug, PartialEq, Eq)]
pub struct JSONEvent<'a, N = &'a str> {
    pub token: JSONToken<'a, N>,
    /// Byte offsets in the original text, including quotes or a container delimiter.
    pub range: std::ops::Range<usize>,
}

/// The structural token expected when a reader rejects malformed input. Consumers choose their own diagnostic wording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JSONExpected {
    Value,
    End,
    ArrayValueOrEnd,
    ArraySeparator,
    ObjectKeyOrEnd,
    ObjectSeparator,
    Key,
    Colon,
}

#[derive(Clone, Copy)]
enum Frame {
    ArrayFirst,
    ArrayValue,
    ArrayAfter,
    ObjectFirst,
    ObjectKey,
    ObjectValue,
    ObjectAfter,
}

enum ReadStep<'a> {
    End,
    Event(JSONEvent<'a, &'a [u8]>),
    Value,
}

/// Open containers. A bounded stack keeps ordinary nesting inline and charges only deeper nesting.
enum Stack {
    Unbounded(Vec<Frame>),
    Bounded(BudgetedSmallVec<[Frame; 16]>),
}

impl Stack {
    fn frames(&mut self) -> &mut [Frame] {
        match self {
            Self::Unbounded(values) => values,
            Self::Bounded(values) => values,
        }
    }

    fn push(&mut self, frame: Frame) -> Result<(), JSONReadError> {
        match self {
            Self::Unbounded(values) => values.push(frame),
            Self::Bounded(values) => values.push(frame)?,
        }
        Ok(())
    }

    fn pop(&mut self) {
        match self {
            Self::Unbounded(values) => {
                values.pop();
            }
            Self::Bounded(values) => {
                values.pop();
            }
        }
    }
}

/// How the consumer will use string tokens. A preserved token still has to obey the escape grammar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JSONStringPolicy {
    Unicode,
    PreserveEscapes,
    NulFreeText,
}

/// Additional string diagnostic information. Offsets refer to the offending byte in the original input, independently of the decoder's consumption position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JSONStringError {
    Control(usize),
    Escape(usize),
    HexDigit(usize),
    RepeatedHighSurrogate,
    Nul,
}

/// Iterative structural decoding charges its nesting stack before allocation. Event payloads borrow the input; consumers own and charge their chosen value representation separately.
pub struct JSONReader<'a, 'c> {
    input: &'a [u8],
    position: usize,
    line: usize,
    line_start: usize,
    token_start: JsonPosition,
    syntax_error: Option<JsonSyntaxError>,
    stack: Stack,
    cancellation: Option<&'c CancellationToken>,
    production: Option<ProductionControl<'c>>,
    root_started: bool,
    expected: JSONExpected,
    depth_limit: Option<usize>,
    string_policy: JSONStringPolicy,
    string_error: Option<JSONStringError>,
    /// The input came from a `str`, so every token between ASCII delimiters is already valid UTF-8.
    validated_utf8: bool,
}

impl<'a, 'c> JSONReader<'a, 'c> {
    pub fn new(input: &'a str, memory: &MemoryBudget, cancellation: &'c CancellationToken) -> Self {
        Self {
            validated_utf8: true,
            ..Self::from_slice(input.as_bytes(), memory, cancellation)
        }
    }

    pub fn from_slice(
        input: &'a [u8],
        memory: &MemoryBudget,
        cancellation: &'c CancellationToken,
    ) -> Self {
        Self {
            input,
            position: 0,
            line: 1,
            line_start: 0,
            token_start: JsonPosition::unlocated(),
            syntax_error: None,
            stack: Stack::Bounded(BudgetedSmallVec::new(memory)),
            cancellation: Some(cancellation),
            production: None,
            root_started: false,
            expected: JSONExpected::Value,
            depth_limit: None,
            string_policy: JSONStringPolicy::Unicode,
            string_error: None,
            validated_utf8: false,
        }
    }

    pub(crate) fn unbounded(input: &'a str) -> Self {
        Self {
            input: input.as_bytes(),
            position: 0,
            line: 1,
            line_start: 0,
            token_start: JsonPosition::unlocated(),
            syntax_error: None,
            stack: Stack::Unbounded(Vec::new()),
            cancellation: None,
            production: None,
            root_started: false,
            expected: JSONExpected::Value,
            depth_limit: None,
            string_policy: JSONStringPolicy::Unicode,
            string_error: None,
            validated_utf8: true,
        }
    }

    /// Read the same borrowed grammar under an ordinary or controlled producer, preserving every active cancellation owner within token scans as well as between events.
    pub fn with_control(input: &'a str, control: &ProductionControl<'c>) -> Self {
        Self {
            validated_utf8: true,
            ..Self::from_slice_with_control(input.as_bytes(), control)
        }
    }

    /// Read borrowed bytes under the original producer; UTF-8 is validated within reached string tokens.
    pub fn from_slice_with_control(input: &'a [u8], control: &ProductionControl<'c>) -> Self {
        Self {
            input,
            position: 0,
            line: 1,
            line_start: 0,
            token_start: JsonPosition::unlocated(),
            syntax_error: None,
            stack: control.budget().map_or_else(
                || Stack::Unbounded(Vec::new()),
                |budget| Stack::Bounded(BudgetedSmallVec::new(budget)),
            ),
            cancellation: None,
            production: Some(*control),
            root_started: false,
            expected: JSONExpected::Value,
            depth_limit: None,
            string_policy: JSONStringPolicy::Unicode,
            string_error: None,
            validated_utf8: false,
        }
    }

    /// Limit open containers for formats whose previous decoder imposed a nesting limit.
    #[must_use]
    pub fn with_depth_limit(mut self, limit: usize) -> Self {
        self.depth_limit = Some(limit);
        self
    }

    /// Match serde's ignored-value byte validation when locating fields in a durable envelope: require four hexadecimal digits after each Unicode escape, without decoding UTF-8 or requiring surrogate pairs in discarded strings. Consumers must decode retained keys and string values with their ordinary strict decoder.
    #[must_use]
    pub fn with_ignored_string_escapes(self) -> Self {
        self.with_string_policy(JSONStringPolicy::PreserveEscapes)
    }

    #[must_use]
    pub fn with_string_policy(mut self, policy: JSONStringPolicy) -> Self {
        self.string_policy = policy;
        self
    }

    pub const fn string_policy(&self) -> JSONStringPolicy {
        self.string_policy
    }

    pub const fn string_error(&self) -> Option<JSONStringError> {
        self.string_error
    }

    /// Start of the current token, before the scanner consumes a partial
    /// string, number or keyword. At end of input this points past any whitespace.
    pub const fn token_start(&self) -> JsonPosition {
        self.token_start
    }

    /// Borrow the failure position and expected structural token after `next_event` returns `InvalidJSON`. No additional traversal or allocation is required.
    pub const fn syntax_position(&self) -> (usize, JSONExpected) {
        (self.position, self.expected)
    }

    pub fn next_event(&mut self) -> Result<Option<JSONEvent<'a>>, JSONReadError> {
        work::inline(self.next_event_with_work(&mut ()))?
            .map(JSONEvent::text_number)
            .transpose()
    }

    /// Resume the same borrowed grammar through the original image work channel. Tokens keep their original source ranges; number tokens expose validated ASCII bytes so constructing a borrowed token never rescans an unbounded numeric literal. No source reads are performed.
    pub async fn next_event_from(
        &mut self,
        input: &mut crate::image_io::AsyncImageInput<'_>,
    ) -> Result<Option<JSONEvent<'a, &'a [u8]>>, JSONReadError> {
        self.next_event_with_work(input).await
    }

    /// Resume borrowed token scanning with the enclosing operation's scheduler and error type.
    pub async fn next_event_with_work<W: Work>(
        &mut self,
        work: &mut W,
    ) -> Result<Option<JSONEvent<'a, &'a [u8]>>, W::Error> {
        self.next_event_with_policy(work, false).await
    }

    async fn next_event_with_policy<W: Work>(
        &mut self,
        work: &mut W,
        raw: bool,
    ) -> Result<Option<JSONEvent<'a, &'a [u8]>>, W::Error> {
        self.next_event_with_numbers(work, raw, &[]).await
    }

    /// Some formats built on the JSON grammar have additional numeric literals.
    pub(crate) fn next_with_numbers(
        &mut self,
        numbers: &[&[u8]],
    ) -> Result<Option<JSONEvent<'a>>, JSONReadError> {
        work::inline(self.next_event_with_numbers(&mut (), false, numbers))?
            .map(JSONEvent::text_number)
            .transpose()
    }

    /// Consume a suffix immediately after a completed value. Ordinary JSON leaves it to the structural reader to reject any trailing input.
    pub(crate) fn take_annotation(&mut self, name: &str) -> bool {
        let Some(rest) = self.input[self.position..].strip_prefix(b"::") else {
            return false;
        };
        if !rest.starts_with(name.as_bytes()) {
            return false;
        }
        self.position = self.input.len() - (rest.len() - name.len());
        true
    }

    async fn next_event_with_numbers<W: Work>(
        &mut self,
        work: &mut W,
        raw: bool,
        numbers: &[&[u8]],
    ) -> Result<Option<JSONEvent<'a, &'a [u8]>>, W::Error> {
        match self.next_step(work, raw).await? {
            ReadStep::End => Ok(None),
            ReadStep::Event(event) => Ok(Some(event)),
            ReadStep::Value => {
                for &literal in numbers {
                    let start = self.position;
                    if self.input[start..].starts_with(literal) {
                        self.keyword(literal, work).await?;
                        return Ok(Some(self.event(
                            start,
                            JSONToken::Number(&self.input[start..self.position]),
                        )));
                    }
                }
                self.value(work, raw).await.map(Some)
            }
        }
    }

    async fn next_step<W: Work>(
        &mut self,
        work: &mut W,
        raw: bool,
    ) -> Result<ReadStep<'a>, W::Error> {
        work.checkpoint().await?;
        self.check()?;
        self.skip_whitespace(work).await?;
        let frame = self.stack.frames().last().copied();
        self.expected = match frame {
            None if self.root_started => JSONExpected::End,
            None | Some(Frame::ArrayValue) => JSONExpected::Value,
            Some(Frame::ArrayFirst) => JSONExpected::ArrayValueOrEnd,
            Some(Frame::ArrayAfter) => JSONExpected::ArraySeparator,
            Some(Frame::ObjectFirst) => JSONExpected::ObjectKeyOrEnd,
            Some(Frame::ObjectKey) => JSONExpected::Key,
            Some(Frame::ObjectValue) => JSONExpected::Colon,
            Some(Frame::ObjectAfter) => JSONExpected::ObjectSeparator,
        };
        match frame {
            None if self.root_started => {
                return if self.position == self.input.len() {
                    Ok(ReadStep::End)
                } else {
                    Err(self.reject(JsonSyntaxKind::TrailingCharacters, true).into())
                };
            }
            None => self.root_started = true,
            Some(Frame::ArrayFirst | Frame::ArrayAfter) => {
                if let Some(event) = self.array_step(work).await? {
                    return Ok(ReadStep::Event(event));
                }
            }
            Some(Frame::ObjectFirst) if self.peek() == Some(b'}') => {
                return self.close_step(JSONToken::EndObject).map_err(Into::into)
            }
            Some(Frame::ObjectAfter) => match self.peek() {
                Some(b'}') => return self.close_step(JSONToken::EndObject).map_err(Into::into),
                Some(b',') => {
                    self.advance(work).await?;
                    self.skip_whitespace(work).await?;
                    self.replace(Frame::ObjectKey);
                    self.expected = JSONExpected::Key;
                }
                None => return Err(self.reject(JsonSyntaxKind::EndOfObject, false).into()),
                _ => {
                    return Err(self
                        .reject(JsonSyntaxKind::ExpectedObjectSeparator, true)
                        .into())
                }
            },
            _ => {}
        }
        match self.stack.frames().last().copied() {
            Some(Frame::ObjectFirst | Frame::ObjectKey) => {
                return self.key(work, raw).await.map(ReadStep::Event);
            }
            Some(Frame::ObjectValue) => {
                if self.peek() != Some(b':') {
                    let kind = if self.peek().is_none() {
                        JsonSyntaxKind::EndOfObject
                    } else {
                        JsonSyntaxKind::ExpectedColon
                    };
                    return Err(self.reject(kind, true).into());
                }
                self.advance(work).await?;
                self.skip_whitespace(work).await?;
                self.replace(Frame::ObjectAfter);
                self.expected = JSONExpected::Value;
            }
            Some(Frame::ArrayValue) if self.peek() == Some(b']') => {
                let kind = if raw {
                    JsonSyntaxKind::ExpectedValue
                } else {
                    JsonSyntaxKind::TrailingComma
                };
                return Err(self.reject(kind, true).into());
            }
            Some(Frame::ArrayFirst | Frame::ArrayValue) => self.replace(Frame::ArrayAfter),
            _ => {}
        }
        Ok(ReadStep::Value)
    }

    fn close_step(
        &mut self,
        token: JSONToken<'a, &'a [u8]>,
    ) -> Result<ReadStep<'a>, JSONReadError> {
        self.close(token)
            .map(|event| ReadStep::Event(event.expect("closing delimiter event")))
    }

    async fn key<W: Work>(
        &mut self,
        work: &mut W,
        raw: bool,
    ) -> Result<JSONEvent<'a, &'a [u8]>, W::Error> {
        if self.peek() != Some(b'"') {
            let kind = match self.peek() {
                None if self.expected == JSONExpected::Key && !raw => JsonSyntaxKind::EndOfValue,
                None => JsonSyntaxKind::EndOfObject,
                Some(b'}') if !raw => JsonSyntaxKind::TrailingComma,
                _ => JsonSyntaxKind::ExpectedKey,
            };
            return Err(self.reject(kind, true).into());
        }
        let start = self.position;
        let key = self
            .string(
                work,
                raw || self.string_policy == JSONStringPolicy::PreserveEscapes,
            )
            .await?;
        self.replace(Frame::ObjectValue);
        Ok(self.event(start, JSONToken::Key(key)))
    }

    async fn value<W: Work>(
        &mut self,
        work: &mut W,
        raw: bool,
    ) -> Result<JSONEvent<'a, &'a [u8]>, W::Error> {
        let start = self.position;
        let Some(byte) = self.peek() else {
            return Err(self.reject(JsonSyntaxKind::EndOfValue, false).into());
        };
        let token = match byte {
            b'n' => {
                self.keyword(b"null", work).await?;
                JSONToken::Null
            }
            b't' => {
                self.keyword(b"true", work).await?;
                JSONToken::Bool(true)
            }
            b'f' => {
                self.keyword(b"false", work).await?;
                JSONToken::Bool(false)
            }
            b'"' => JSONToken::String(
                self.string(
                    work,
                    raw || self.string_policy == JSONStringPolicy::PreserveEscapes,
                )
                .await?,
            ),
            b'-' | b'0'..=b'9' => JSONToken::Number(self.number_with_policy(work, raw).await?),
            b'[' | b'{' => {
                if !raw
                    && self
                        .depth_limit
                        .is_some_and(|limit| self.stack.frames().len() >= limit)
                {
                    return Err(self.reject(JsonSyntaxKind::DepthLimit, true).into());
                }
                let array = self.peek() == Some(b'[');
                self.stack.push(if array {
                    Frame::ArrayFirst
                } else {
                    Frame::ObjectFirst
                })?;
                self.advance(work).await?;
                if array {
                    JSONToken::StartArray
                } else {
                    JSONToken::StartObject
                }
            }
            _ => return Err(self.reject(JsonSyntaxKind::ExpectedValue, true).into()),
        };
        self.check()?;
        Ok(self.event(start, token))
    }

    fn replace(&mut self, frame: Frame) {
        *self.stack.frames().last_mut().expect("open JSON container") = frame;
    }

    fn close(
        &mut self,
        token: JSONToken<'a, &'a [u8]>,
    ) -> Result<Option<JSONEvent<'a, &'a [u8]>>, JSONReadError> {
        let start = self.position;
        self.position += 1;
        self.check()?;
        self.stack.pop();
        Ok(Some(self.event(start, token)))
    }

    fn event(&self, start: usize, token: JSONToken<'a, &'a [u8]>) -> JSONEvent<'a, &'a [u8]> {
        JSONEvent {
            token,
            range: start..self.position,
        }
    }

    fn check(&self) -> Result<(), JSONReadError> {
        if let Some(cancellation) = self.cancellation {
            cancellation.check()?;
        }
        if let Some(production) = self.production {
            production.check_cancellation()?;
        }
        Ok(())
    }
}

impl<'a> JSONEvent<'a, &'a [u8]> {
    fn text_number(self) -> Result<JSONEvent<'a>, JSONReadError> {
        let token = match self.token {
            JSONToken::Null => JSONToken::Null,
            JSONToken::Bool(value) => JSONToken::Bool(value),
            JSONToken::Number(value) => JSONToken::Number(
                std::str::from_utf8(value).map_err(|_| JSONReadError::InvalidJSON)?,
            ),
            JSONToken::String(value) => JSONToken::String(value),
            JSONToken::Key(value) => JSONToken::Key(value),
            JSONToken::StartArray => JSONToken::StartArray,
            JSONToken::EndArray => JSONToken::EndArray,
            JSONToken::StartObject => JSONToken::StartObject,
            JSONToken::EndObject => JSONToken::EndObject,
        };
        Ok(JSONEvent {
            token,
            range: self.range,
        })
    }
}

impl From<crate::image_io::ImageIoError> for JSONReadError {
    fn from(error: crate::image_io::ImageIoError) -> Self {
        use crate::image_io::ImageIoError;
        match error {
            ImageIoError::Memory(error) => Self::Memory(error),
            ImageIoError::Cancelled(error) => Self::Cancelled(error),
            ImageIoError::Invalid | ImageIoError::Io(_) => Self::InvalidJSON,
        }
    }
}

#[cfg(test)]
mod tests;
