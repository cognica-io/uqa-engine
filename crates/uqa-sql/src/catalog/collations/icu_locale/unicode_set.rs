//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! ICU collation UnicodeSets. The builder needs scalar membership, including the scalar
//! members of string sets. Multicharacter strings never start a suppression by themselves.

mod data;
mod escape;
mod properties;
#[cfg(test)]
mod tests;

use super::rule_reader::RuleReader;
use crate::SQLError;
use data::Class;
use uqa_core::memory::{Produced, ProductionControl, ProductionSmallVec, ProductionVec};

// ICU 76.1 UnicodeSet::applyPattern permits nested depth zero through 100.
const MAX_DEPTH: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Class(Class),
    Union,
    Intersect,
    Subtract,
    Complement,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RuleSet(Produced<Vec<Operation>>);

impl RuleSet {
    pub(crate) fn contains(
        &self,
        code: u32,
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        let mut stack = [false; MAX_DEPTH + 3];
        let mut used = 0;
        for &op in self.0.iter() {
            control.check()?;
            match op {
                Operation::Class(class) => {
                    stack[used] = class.contains(code);
                    used += 1;
                }
                Operation::Complement => stack[used - 1] = !stack[used - 1],
                Operation::Union | Operation::Intersect | Operation::Subtract => {
                    used -= 1;
                    let rhs = stack[used];
                    let lhs = &mut stack[used - 1];
                    match op {
                        Operation::Union => *lhs |= rhs,
                        Operation::Intersect => *lhs &= rhs,
                        _ => *lhs &= !rhs,
                    }
                }
            }
        }
        debug_assert_eq!(used, 1);
        Ok(stack[0])
    }
}

#[derive(Clone, Copy, Default)]
enum Last {
    #[default]
    None,
    Code(u32),
    Set,
}

#[derive(Clone, Copy)]
struct Frame {
    last: Last,
    op: Operation,
    inverted: bool,
}

struct Parser<'text, 'c> {
    reader: RuleReader<'text, 'c>,
    program: ProductionVec<'c, Operation>,
}

impl<'text> RuleReader<'text, '_> {
    pub(super) fn rule_set(&mut self) -> Result<RuleSet, SQLError> {
        // The collation grammar extracts the balanced bracket pair before the UnicodeSet
        // grammar interprets escapes. This also determines which closing bracket ends the option.
        let start = self.rest;
        let mut depth = 0_usize;
        loop {
            match self.advance()?.ok_or_else(|| self.invalid())? {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
        let pattern = &start[..start.len() - self.rest.len()];
        self.whitespace()?;
        if !self.consume(']') {
            return Err(self.invalid());
        }
        let reader = RuleReader {
            locale: self.locale,
            rules: self.rules,
            rest: pattern,
            control: self.control,
        };
        Parser {
            reader,
            program: ProductionVec::new(self.control),
        }
        .parse()
    }
}

impl<'text> Parser<'text, '_> {
    fn open(&mut self) -> Result<Frame, SQLError> {
        if !self.reader.consume('[') {
            return Err(self.reader.invalid());
        }
        self.reader.whitespace()?;
        let inverted = self.reader.consume('^');
        self.reader.whitespace()?;
        let last = if self.reader.consume('-') {
            Last::Code(u32::from(b'-'))
        } else {
            Last::None
        };
        self.program.push_copy(Operation::Class(Class::EMPTY))?;
        Ok(Frame {
            last,
            op: Operation::Union,
            inverted,
        })
    }

    fn add(&mut self, class: Class, op: Operation) -> Result<(), SQLError> {
        self.program.push_copy(Operation::Class(class))?;
        Ok(self.program.push_copy(op)?)
    }

    fn flush(&mut self, frame: &mut Frame) -> Result<(), SQLError> {
        if let Last::Code(code) = std::mem::take(&mut frame.last) {
            self.add(Class::Range(code, code), Operation::Union)?;
        }
        Ok(())
    }

    fn scalar(&mut self, frame: &mut Frame, code: u32) -> Result<(), SQLError> {
        match (frame.last, frame.op) {
            (Last::Code(first), Operation::Subtract) if first < code => {
                self.add(Class::Range(first, code), Operation::Union)?;
                frame.last = Last::None;
                frame.op = Operation::Union;
            }
            (_, Operation::Union) => {
                self.flush(frame)?;
                frame.last = Last::Code(code);
            }
            _ => return Err(self.reader.invalid()),
        }
        Ok(())
    }

    fn literal(&mut self) -> Result<(u32, bool), SQLError> {
        if self.reader.consume('\\') {
            let (code, tail) =
                escape::escaped(self.reader.rest).ok_or_else(|| self.reader.invalid())?;
            self.reader.rest = tail;
            Ok((code, true))
        } else {
            Ok((
                u32::from(
                    self.reader
                        .advance()?
                        .ok_or_else(|| self.reader.invalid())?,
                ),
                false,
            ))
        }
    }

    fn string(&mut self, frame: &mut Frame) -> Result<(), SQLError> {
        if frame.op != Operation::Union {
            return Err(self.reader.invalid());
        }
        self.flush(frame)?;
        let mut first = None;
        let mut single = false;
        loop {
            self.reader.whitespace()?;
            let (code, escaped) = self.literal()?;
            if !escaped && code == u32::from(b'}') {
                break;
            }
            single = first.is_none();
            first.get_or_insert(code);
        }
        if let Some(code) = first.filter(|_| single) {
            self.add(Class::Range(code, code), Operation::Union)?;
        }
        Ok(())
    }

    fn starts_property(&self) -> bool {
        ["[:", "\\p", "\\P", "\\N"]
            .iter()
            .any(|p| self.reader.rest.starts_with(p))
    }

    fn property(&mut self) -> Result<(), SQLError> {
        let mut named = false;
        let inverted;
        let end = if self.reader.consume('[') {
            self.reader.consume(':');
            self.reader.whitespace()?;
            inverted = self.reader.consume('^');
            ":]"
        } else {
            self.reader.consume('\\');
            let marker = self.reader.advance()?;
            named = marker == Some('N');
            inverted = marker == Some('P');
            self.reader.whitespace()?;
            if !self.reader.consume('{') {
                return Err(self.reader.invalid());
            }
            "}"
        };
        let start = self.reader.rest;
        while !self.reader.rest.starts_with(end) {
            let ch = self
                .reader
                .advance()?
                .ok_or_else(|| self.reader.invalid())?;
            if !data::is_property_character(ch) {
                return Err(self.reader.invalid());
            }
        }
        let raw = &start[..start.len() - self.reader.rest.len()];
        self.reader.rest = &self.reader.rest[end.len()..];
        let class = if named {
            properties::named(raw, &self.reader.control)?
        } else {
            properties::resolve(raw, &self.reader.control)?
        };
        self.program.push_copy(Operation::Class(
            class.ok_or_else(|| self.reader.invalid())?,
        ))?;
        if inverted {
            self.program.push_copy(Operation::Complement)?;
        }
        Ok(())
    }

    fn close(&mut self, frame: &mut Frame) -> Result<(), SQLError> {
        self.flush(frame)?;
        match frame.op {
            Operation::Subtract => self.add(
                Class::Range(u32::from(b'-'), u32::from(b'-')),
                Operation::Union,
            )?,
            Operation::Intersect => return Err(self.reader.invalid()),
            _ => {}
        }
        if frame.inverted {
            self.program.push_copy(Operation::Complement)?;
        }
        Ok(())
    }

    fn parse(mut self) -> Result<RuleSet, SQLError> {
        if self.starts_property() {
            self.property()?;
        } else {
            let mut parents = ProductionSmallVec::<[Frame; 4]>::new(self.reader.control);
            let mut frame = self.open()?;
            loop {
                self.reader.whitespace()?;
                if self.starts_property() || self.reader.rest.starts_with('[') {
                    if matches!(frame.last, Last::Code(_)) && frame.op != Operation::Union {
                        return Err(self.reader.invalid());
                    }
                    self.flush(&mut frame)?;
                    if self.starts_property() {
                        self.property()?;
                        self.program.push_copy(frame.op)?;
                        frame.op = Operation::Union;
                        frame.last = Last::Set;
                    } else {
                        if parents.len() == MAX_DEPTH {
                            return Err(self.reader.invalid());
                        }
                        parents.push(frame)?;
                        frame = self.open()?;
                    }
                } else if self.reader.consume(']') {
                    self.close(&mut frame)?;
                    let Some(parent) = parents.pop() else { break };
                    frame = parent;
                    self.program.push_copy(frame.op)?;
                    frame.op = Operation::Union;
                    frame.last = Last::Set;
                } else if self.reader.consume('{') {
                    self.string(&mut frame)?;
                } else if self.reader.consume('^') {
                    return Err(self.reader.invalid());
                } else if self.reader.consume('&') {
                    if !matches!(frame.last, Last::Set) || frame.op != Operation::Union {
                        return Err(self.reader.invalid());
                    }
                    frame.op = Operation::Intersect;
                } else if self.reader.consume('-') {
                    if frame.op != Operation::Union {
                        return Err(self.reader.invalid());
                    }
                    if matches!(frame.last, Last::None) {
                        self.reader.whitespace()?;
                        if !self.reader.rest.starts_with(']') {
                            return Err(self.reader.invalid());
                        }
                    }
                    frame.op = Operation::Subtract;
                } else if self.reader.consume('$') {
                    self.reader.whitespace()?;
                    if self.reader.rest.starts_with(']') {
                        if frame.op != Operation::Union {
                            return Err(self.reader.invalid());
                        }
                        // ICU's UnicodeMatcher anchor is U+FFFF.
                        self.scalar(&mut frame, 0xffff)?;
                    } else {
                        self.scalar(&mut frame, u32::from(b'$'))?;
                    }
                } else {
                    let (code, _) = self.literal()?;
                    self.scalar(&mut frame, code)?;
                }
            }
        }
        self.reader.whitespace()?;
        if !self.reader.rest.is_empty() {
            return Err(self.reader.invalid());
        }
        Ok(RuleSet(self.program.finish()?))
    }
}
