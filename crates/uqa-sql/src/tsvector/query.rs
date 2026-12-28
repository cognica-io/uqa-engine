//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` text search queries. Children precede the operator that consumes them.
//! The flat order supports iterative parsing, printing, evaluation and retirement.

use super::{
    error, quote_word, space, Input, Syntax, MAX_STRING_OFFSET, POSITION_LIMIT, WORD_LIMIT,
};
use crate::SQLError;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionSmallVec, ProductionString, ProductionVec},
    Value,
};

type Result<T> = std::result::Result<T, SQLError>;

#[derive(Default, Clone, Copy)]
struct Modifiers {
    prefix: bool,
    weights: u8,
}

impl Modifiers {
    fn parse(input: &mut Input<'_>, control: &ProductionControl<'_>) -> Result<Self> {
        let mut result = Self::default();
        if input.chars.next_if_eq(&':').is_some() {
            while let Some(c) = input
                .chars
                .next_if(|c| matches!(c.to_ascii_uppercase(), 'A'..='D' | '*'))
            {
                control.check()?;
                if c == '*' {
                    result.prefix = true;
                } else {
                    result.weights |= 1 << (b'D' - c.to_ascii_uppercase() as u8);
                }
            }
        }
        Ok(result)
    }

    fn render(self, out: &mut ProductionString<'_>) -> Result<()> {
        if self.prefix || self.weights != 0 {
            out.push(':')?;
            if self.prefix {
                out.push('*')?;
            }
            for weight in b'A'..=b'D' {
                if self.weights & (1 << (b'D' - weight)) != 0 {
                    out.push(char::from(weight))?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operator {
    Or,
    And,
    Phrase(i16),
    Not,
}

impl Operator {
    const fn priority(self) -> u8 {
        match self {
            Self::Or => 1,
            Self::And => 2,
            Self::Phrase(_) => 3,
            Self::Not => 4,
        }
    }

    fn phrase(
        input: &mut Input<'_>,
        source: &QueryInput<'_, '_>,
        control: &ProductionControl<'_>,
    ) -> Result<Self> {
        let negative = input.chars.next_if_eq(&'-').is_some();
        if negative {
            if input.chars.next_if_eq(&'>').is_some() {
                return Ok(Self::Phrase(1));
            }
            if !matches!(source, QueryInput::Datum) {
                return Err(input.syntax());
            }
        }
        let mut value = None;
        while let Some(c) = input.chars.next_if(char::is_ascii_digit) {
            control.check()?;
            let digit = i32::from(c as u8 - b'0');
            value = Some(
                value
                    .unwrap_or(0i32)
                    .saturating_mul(10)
                    .saturating_add(digit),
            );
        }
        let magnitude = value.ok_or_else(|| input.syntax())?;
        let distance = if negative { -magnitude } else { magnitude };
        let invalid = || {
            error("22023", format!("distance in phrase operator must be an integer value between zero and {POSITION_LIMIT} inclusive"))
        };
        if !matches!(source, QueryInput::Datum) && magnitude > i32::from(POSITION_LIMIT) {
            return Err(invalid());
        }
        input.chars.next_if_eq(&'>').ok_or_else(|| input.syntax())?;
        Ok(Self::Phrase(
            i16::try_from(distance).map_err(|_| invalid())?,
        ))
    }

    fn render(self, out: &mut ProductionString<'_>, control: &ProductionControl<'_>) -> Result<()> {
        match self {
            Self::Not => out.push('!')?,
            Self::Or => out.push_str(" | ")?,
            Self::And => out.push_str(" & ")?,
            Self::Phrase(1) => out.push_str(" <-> ")?,
            Self::Phrase(n) => out.push_str(&control.format(format_args!(" <{n}> "))?)?,
        }
        Ok(())
    }
}

struct Word {
    text: String,
    modifiers: Modifiers,
}

enum Item {
    Word(Word),
    Operation {
        op: Operator,
        left: Option<usize>,
        right: usize,
    },
}

/// Stop words preserve the distance to the nearest surviving operand.
/// Absorb skipped widths at the next phrase boundary while reducing, so
/// removing a subtree never requires shifting or rescanning the item list.
#[derive(Clone, Copy, Default)]
struct Root {
    index: Option<usize>,
    before: i32,
    after: i32,
}

impl Root {
    fn item(index: usize) -> Self {
        Self {
            index: Some(index),
            ..Self::default()
        }
    }

    fn combine(
        mut self,
        mut right: Self,
        op: Operator,
        emit: impl FnOnce(Operator, usize, usize) -> Result<usize>,
    ) -> Result<Self> {
        let distance = match op {
            Operator::Phrase(n) => Some(i32::from(n)),
            _ => None,
        };
        Ok(match (self.index, right.index) {
            (None, None) => {
                let gap = distance.map_or_else(
                    || self.before.max(right.before),
                    |n| self.before.wrapping_add(n).wrapping_add(right.before),
                );
                Self {
                    index: None,
                    before: gap,
                    after: gap,
                }
            }
            (None, Some(_)) => {
                if let Some(n) = distance {
                    right.before = right.before.wrapping_add(n).wrapping_add(self.before);
                }
                right
            }
            (Some(_), None) => {
                if let Some(n) = distance {
                    self.after = self.after.wrapping_add(n).wrapping_add(right.after);
                }
                self
            }
            (Some(a), Some(b)) => {
                if let Some(n) = distance {
                    // PostgreSQL compares pending gaps as int and narrows only the surviving QueryOperator.distance.
                    let span = n.wrapping_add(self.after).wrapping_add(right.before);
                    Self {
                        index: Some(emit(Operator::Phrase(span as i16), a, b)?),
                        before: self.before,
                        after: right.after,
                    }
                } else {
                    Self::item(emit(op, a, b)?)
                }
            }
        })
    }
}

/// SQL text accepts only written distances. Removing stop words can combine
/// adjacent distances into any signed 16-bit value in an existing datum.
enum QueryInput<'a, 'n> {
    Literal,
    Normalize(&'a mut super::normalize::Normalizer<'n>),
    Datum,
}

struct Parser<'a> {
    items: ProductionVec<'a, Item>,
    roots: ProductionSmallVec<'a, [Root; 8]>,
    operators: ProductionSmallVec<'a, [Option<Operator>; 8]>,
    offset: usize,
    control: ProductionControl<'a>,
}

impl<'a> Parser<'a> {
    fn word(
        &mut self,
        text: Produced<String>,
        modifiers: Modifiers,
        input: &Input<'_>,
    ) -> Result<()> {
        if text.len() >= WORD_LIMIT || self.offset >= MAX_STRING_OFFSET {
            let message = if text.len() >= WORD_LIMIT {
                "word is too long"
            } else {
                "value is too big"
            };
            return Err(error(
                "54000",
                format!("{message} in tsquery: \"{}\"", input.source),
            ));
        }
        self.offset += text.len() + 1;
        let (text, memory) = text.into_parts();
        self.roots.push(Root::item(self.items.len()))?;
        self.items.push_produced(
            self.control
                .finish(Item::Word(Word { text, modifiers }), memory)?,
        )?;
        Ok(())
    }

    fn operation(&mut self, op: Operator, left: Option<usize>, right: usize) -> Result<usize> {
        let index = self.items.len();
        self.items.push_produced(self.control.finish(
            Item::Operation { op, left, right },
            self.control.empty_reservation(),
        )?)?;
        Ok(index)
    }

    fn reduce(&mut self, op: Operator, input: &Input<'_>) -> Result<()> {
        let mut right = self.roots.pop().ok_or_else(|| input.syntax())?;
        let result = if op == Operator::Not {
            if let Some(child) = right.index {
                right.index = Some(self.operation(op, None, child)?);
            }
            right
        } else {
            let left = self.roots.pop().ok_or_else(|| input.syntax())?;
            left.combine(right, op, |selected, a, b| {
                self.operation(selected, Some(a), b)
            })?
        };
        self.roots.push(result)?;
        Ok(())
    }

    fn operands(
        &mut self,
        word: Produced<String>,
        modifiers: Modifiers,
        input: &Input<'_>,
        normalizer: Option<&mut super::normalize::Normalizer<'_>>,
    ) -> Result<()> {
        let Some(normalizer) = normalizer else {
            return self.word(word, modifiers, input);
        };
        let mut previous = None;
        let control = self.control;
        normalizer.lexemes(&word, &control, |position, term| {
            self.word(term, modifiers, input)?;
            if let Some(last) = previous {
                let distance = position - last;
                self.reduce(
                    if distance == 0 {
                        Operator::And
                    } else {
                        Operator::Phrase(i16::try_from(distance).expect("14-bit word positions"))
                    },
                    input,
                )?;
            }
            previous = Some(position);
            Ok(())
        })?;
        if previous.is_none() {
            self.roots.push(Root::default())?;
        }
        Ok(())
    }

    fn operator(&mut self, incoming: Operator, input: &Input<'_>) -> Result<()> {
        while let Some(&Some(top)) = self.operators.last() {
            if top.priority() < incoming.priority() || incoming == Operator::Not {
                break;
            }
            self.operators.pop();
            self.reduce(top, input)?;
        }
        self.operators.push(Some(incoming))?;
        Ok(())
    }

    fn close(&mut self, input: &Input<'_>, parenthesized: bool) -> Result<()> {
        while let Some(next) = self.operators.pop() {
            match next {
                Some(op) => self.reduce(op, input)?,
                None if parenthesized => return Ok(()),
                None => return Err(input.syntax()),
            }
        }
        if parenthesized {
            return Err(input.syntax());
        }
        Ok(())
    }

    fn parse(
        text: &str,
        control: ProductionControl<'a>,
        mut source: QueryInput<'_, '_>,
    ) -> Result<Produced<Vec<Item>>> {
        control.check()?;
        let mut parser = Self {
            items: ProductionVec::new(control),
            roots: ProductionSmallVec::new(control),
            operators: ProductionSmallVec::new(control),
            offset: 0,
            control,
        };
        let mut input = Input {
            syntax: Syntax::Query,
            source: text,
            chars: text.chars().peekable(),
        };
        let mut operand = true;
        while let Some(c) = input.chars.next() {
            control.check()?;
            if space(c) {
                continue;
            }
            if operand {
                match c {
                    '!' => parser.operator(Operator::Not, &input)?,
                    '(' => parser.operators.push(None)?,
                    ':' => return Err(input.syntax()),
                    _ => {
                        let word = input.word(c, &control)?;
                        let modifiers = Modifiers::parse(&mut input, &control)?;
                        let normalizer = match &mut source {
                            QueryInput::Normalize(normalizer) => Some(&mut **normalizer),
                            QueryInput::Literal | QueryInput::Datum => None,
                        };
                        parser.operands(word, modifiers, &input, normalizer)?;
                        operand = false;
                    }
                }
            } else if c == ')' {
                parser.close(&input, true)?;
            } else {
                let op = match c {
                    '&' => Operator::And,
                    '|' => Operator::Or,
                    '<' => Operator::phrase(&mut input, &source, &control)?,
                    _ => return Err(input.syntax()),
                };
                parser.operator(op, &input)?;
                operand = true;
            }
        }
        if operand && !parser.operators.is_empty() {
            return Err(error("42601", format!("no operand in tsquery: \"{text}\"")));
        }
        parser.close(&input, false)?;
        if let QueryInput::Normalize(normalizer) = source {
            if parser.items.is_empty() {
                normalizer.empty(text, !parser.roots.is_empty());
            }
        }
        Ok(parser.items.finish()?)
    }
}

fn render(items: &[Item], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    enum Part {
        Node {
            index: usize,
            parent: u8,
            right_phrase: bool,
        },
        Op(Operator),
        Close,
    }
    let mut pending = ProductionSmallVec::<[Part; 8]>::new(*control);
    let mut out = ProductionString::new(*control);
    if let Some(index) = items.len().checked_sub(1) {
        pending.push(Part::Node {
            index,
            parent: 0,
            right_phrase: false,
        })?;
    }
    while let Some(part) = pending.pop() {
        control.check()?;
        match part {
            Part::Close => out.push_str(" )")?,
            Part::Op(op) => op.render(&mut out, control)?,
            Part::Node {
                index,
                parent,
                right_phrase,
            } => match &items[index] {
                Item::Word(word) => {
                    quote_word(&mut out, &word.text)?;
                    word.modifiers.render(&mut out)?;
                }
                Item::Operation { op, left, right } => {
                    let priority = op.priority();
                    let phrase = matches!(op, Operator::Phrase(_));
                    if priority < parent || (phrase && right_phrase) {
                        out.push_str("( ")?;
                        pending.push(Part::Close)?;
                    }
                    pending.push(Part::Node {
                        index: *right,
                        parent: priority,
                        right_phrase: phrase,
                    })?;
                    pending.push(Part::Op(*op))?;
                    if let Some(left) = *left {
                        pending.push(Part::Node {
                            index: left,
                            parent: priority,
                            right_phrase: false,
                        })?;
                    }
                }
            },
        }
    }
    let (text, memory) = out.finish()?.into_parts();
    Ok(control.finish(Value::Str(text), memory)?)
}

/// A normalized query can contain distances that literal input cannot express.
pub(crate) fn cast(
    value: &Value,
    source: Option<&crate::ColumnType>,
    control: &ProductionControl<'_>,
    notice: impl FnOnce(crate::SQLNotice),
) -> Result<Produced<Value>> {
    let (Value::Str(text) | Value::FixedChar(text)) = value else {
        return Err(SQLError::TypeMismatch("tsquery input requires text".into()));
    };
    if matches!(source, Some(crate::ColumnType::TSQuery)) {
        return Ok(control.copy_value(value)?);
    }
    input(text, control, notice)
}

#[cfg(test)]
pub(crate) fn canonical_text(
    input: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    self::input(input, control, |_| {})
}

fn input(
    text: &str,
    control: &ProductionControl<'_>,
    notice: impl FnOnce(crate::SQLNotice),
) -> Result<Produced<Value>> {
    let items = Parser::parse(text, *control, QueryInput::Literal)?;
    if items.is_empty() {
        notice(empty_query(text));
    }
    render(&items, control)
}

pub(super) fn normalized(
    text: &str,
    control: &ProductionControl<'_>,
    normalizer: &mut super::normalize::Normalizer<'_>,
) -> Result<Produced<Value>> {
    render(
        &Parser::parse(text, *control, QueryInput::Normalize(normalizer))?,
        control,
    )
}

mod evaluate;
pub(crate) use evaluate::matches;

pub(super) fn empty_query(text: &str) -> crate::SQLNotice {
    crate::SQLNotice::notice(format!(
        "text-search query doesn't contain lexemes: \"{text}\""
    ))
}
