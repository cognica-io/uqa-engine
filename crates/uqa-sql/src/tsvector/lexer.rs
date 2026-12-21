//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The default text search parser emits overlapping words and URLs. It
//! retains byte offsets into the source while considering longer tokens.

mod rules;
use crate::catalog::{collations::CollationCtype, databases, text_search::Token};
use crate::SQLError;
use icu_properties::{
    props::{Alphabetic, GeneralCategory},
    CodePointMapData, CodePointSetData,
};
use rules::State;
use uqa_core::memory::{ProductionControl, ProductionSmallVec};

type Result<T> = std::result::Result<T, SQLError>;

#[derive(Clone, Copy)]
enum Predicate {
    Any,
    End,
    Is(char),
    Digit,
    Hex,
    ASCIILetter,
    Letter,
    Alphanumeric,
    NonWord,
    Whitespace,
    Continuation,
    Ignored,
    OnlyHost,
    URLCharacter,
    HostAhead,
    PathAhead,
}

#[derive(Clone, Copy)]
enum Action {
    Advance,
    Go(State),
    Try(State),
    Revert,
    Merge,
    Restart(State),
    ReadAgain(State),
    TagNameEnd(State),
    Emit(Token, State),
    Parts(Token, State),
    HostAndPath(Token, State),
}

#[derive(Clone, Copy)]
enum Branch {
    Keep,
    Discard,
    Finish,
}

type Rule = (Predicate, Action, Branch);

#[derive(Default, Clone, Copy)]
struct Cursor {
    state: State,
    offset: usize,
    resume: usize,
}

struct Scanner<'a> {
    cursor: Cursor,
    alternatives: ProductionSmallVec<'a, [Cursor; 4]>,
    ignored: bool,
    host_only: bool,
    ctype: CollationCtype<'static>,
    control: ProductionControl<'a>,
}

// In a multibyte database with C character classification, the default
// PostgreSQL parser treats every non-ASCII character as a letter, including
// punctuation and separators. The selected dictionary then folds the word.
fn letter(c: char, ctype: CollationCtype<'_>) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphabetic();
    }
    ctype == CollationCtype::ASCII
        || CodePointSetData::new::<Alphabetic>().contains(c)
        || CodePointMapData::<GeneralCategory>::new().get(c) == GeneralCategory::DecimalNumber
}

fn continuation(c: char) -> bool {
    !c.is_ascii()
        && (matches!(
            CodePointMapData::<GeneralCategory>::new().get(c),
            GeneralCategory::EnclosingMark
                | GeneralCategory::NonspacingMark
                | GeneralCategory::Format
        ) || rules::spacing_continuation(c))
}

impl<'a> Scanner<'a> {
    fn new(control: ProductionControl<'a>, ctype: CollationCtype<'static>) -> Self {
        Self {
            cursor: Cursor::default(),
            alternatives: ProductionSmallVec::new(control),
            ignored: false,
            ctype,
            host_only: false,
            control,
        }
    }
    fn look_ahead(&mut self, remaining: &str, kind: Token) -> Result<bool> {
        // The host-only mode rejects nested email probes. A path probe
        // starts directly in the path grammar and never initiates a probe.
        let mut probe = Self::new(self.control, self.ctype);
        if kind == Token::Host {
            probe.host_only = true;
        } else {
            probe.cursor.state = State::URLPathFirst;
        }
        if let Some((token, word)) = probe.next(remaining)? {
            if token == kind {
                self.cursor.offset += word.len();
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn accepts(&mut self, predicate: Predicate, text: &str, c: Option<char>) -> Result<bool> {
        use Predicate::{
            ASCIILetter, Alphanumeric, Any, Continuation, Digit, End, Hex, HostAhead, Ignored, Is,
            Letter, NonWord, OnlyHost, PathAhead, URLCharacter, Whitespace,
        };
        Ok(match predicate {
            Any => true,
            End => c.is_none(),
            Is(ch) => c == Some(ch),
            Digit => c.is_some_and(|ch| ch.is_ascii_digit()),
            Hex => c.is_some_and(|ch| ch.is_ascii_hexdigit()),
            ASCIILetter => c.is_some_and(|ch| ch.is_ascii_alphabetic()),
            Letter => c.is_some_and(|ch| letter(ch, self.ctype)),
            Alphanumeric => c.is_some_and(|ch| ch.is_ascii_digit() || letter(ch, self.ctype)),
            NonWord => !c.is_some_and(|ch| ch.is_ascii_digit() || letter(ch, self.ctype)),
            Whitespace => c.is_some_and(|ch| {
                if ch.is_ascii() {
                    matches!(ch, '\t'..='\r' | ' ')
                } else {
                    self.ctype != CollationCtype::ASCII
                        && ch.is_whitespace()
                        && !matches!(ch, '\u{a0}' | '\u{85}' | '\u{2007}' | '\u{202f}')
                }
            }),
            Continuation => c.is_some_and(continuation),
            Ignored => self.ignored,
            OnlyHost => std::mem::take(&mut self.host_only),
            URLCharacter => c.is_some_and(|ch| {
                ch.is_ascii_graphic()
                    && !matches!(ch, '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}')
            }),
            HostAhead => self.look_ahead(text, Token::Host)?,
            PathAhead => self.look_ahead(text, Token::URLPath)?,
        })
    }

    fn tag(&mut self, text: &str) {
        for tag in ["script", "style"] {
            if let Some(n) = text.strip_prefix("</") {
                if n.eq_ignore_ascii_case(tag) {
                    self.ignored = false;
                }
            } else if text
                .strip_prefix('<')
                .is_some_and(|n| n.eq_ignore_ascii_case(tag))
            {
                self.ignored = true;
            }
        }
    }

    fn next<'s>(&mut self, text: &'s str) -> Result<Option<(Token, &'s str)>> {
        let start = self.cursor.offset;
        if start == text.len() {
            return Ok(None);
        }
        self.cursor.resume = 0;
        loop {
            self.control.check()?;
            let remaining = &text[self.cursor.offset..];
            let c = remaining.chars().next();
            let choices = self.cursor.state.rules();
            let mut index = std::mem::take(&mut self.cursor.resume);
            let (action, branch) = loop {
                let (predicate, action, branch) = choices[index];
                index += 1;
                if self.accepts(predicate, remaining, c)? {
                    break (action, branch);
                }
            };
            match branch {
                Branch::Keep => {}
                Branch::Discard => {
                    self.alternatives.pop();
                }
                Branch::Finish => self.alternatives.clear(),
            }
            use Action::{
                Advance, Emit, Go, HostAndPath, Merge, Parts, ReadAgain, Restart, Revert,
                TagNameEnd, Try,
            };
            match action {
                Advance => {}
                Go(state) => self.cursor.state = state,
                Try(state) => {
                    self.alternatives.push(Cursor {
                        resume: index,
                        ..self.cursor
                    })?;
                    self.cursor.state = state;
                }
                Revert => {
                    let Some(cursor) = self.alternatives.pop() else {
                        return Ok(None);
                    };
                    self.cursor = cursor;
                    continue;
                }
                Merge => {
                    if let Some(cursor) = self.alternatives.pop() {
                        self.cursor.state = cursor.state;
                    }
                }
                ReadAgain(state) | Restart(state) => {
                    if matches!(action, Restart(_)) {
                        self.cursor.offset = start;
                    }
                    self.cursor.state = state;
                    continue;
                }
                TagNameEnd(state) => {
                    self.tag(&text[start..self.cursor.offset]);
                    self.cursor.state = state;
                }
                Emit(token, state) | Parts(token, state) | HostAndPath(token, state) => {
                    let word = &text[start..self.cursor.offset];
                    self.cursor.state = state;
                    if matches!(action, Parts(..) | HostAndPath(..)) {
                        self.cursor.offset = start;
                        self.host_only = matches!(action, HostAndPath(..));
                    }
                    return Ok(Some((token, word)));
                }
            }
            let Some(c) = c else {
                return Ok(None);
            };
            self.cursor.offset += c.len_utf8();
        }
    }
}

pub(super) fn tokens<'s>(
    input: &'s str,
    control: &ProductionControl<'_>,
    mut visit: impl FnMut(Token, &'s str) -> Result<()>,
) -> Result<()> {
    let mut scanner = Scanner::new(*control, databases::LIBC_LOCALE.ctype()?);
    while let Some((kind, text)) = scanner.next(input)? {
        visit(kind, text)?;
    }
    Ok(())
}
