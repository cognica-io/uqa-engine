//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` jsonpath version 1. Each item starts at its tag. The next link and all child links are byte distances from that tag, even when the preceding item ends between words.

use super::{
    grammar, Expression, Index, Node, Operator, Path, Produced, ProductionControl, Result, Step,
    Subscript, Term, Values,
};
use crate::expr::datums::encoding::{append, header, invalid, pad_to};
use uqa_core::{memory::ProductionVec, DecimalValue};

const VERSION: u32 = 1;
const LAX: u32 = 1 << 31;

// JsonPathItemType in PostgreSQL's utils/jsonpath.h.
const NULL: u8 = 0;
const STRING: u8 = 1;
const NUMERIC: u8 = 2;
const BOOLEAN: u8 = 3;
const NOT: u8 = 6;
const UNKNOWN: u8 = 7;
const PLUS: u8 = 14;
const MINUS: u8 = 15;
const ELEMENTS: u8 = 21;
const MEMBERS: u8 = 22;
const INDICES: u8 = 23;
const KEY: u8 = 25;
const CURRENT: u8 = 26;
const ROOT: u8 = 27;
const VARIABLE: u8 = 28;
const FILTER: u8 = 29;
const EXISTS: u8 = 30;
const LAST: u8 = 40;

impl Operator {
    fn from_tag(tag: u8) -> Result<Self> {
        [
            Self::And,
            Self::Or,
            Self::Equal,
            Self::Unequal,
            Self::Less,
            Self::Greater,
            Self::LessEqual,
            Self::GreaterEqual,
            Self::StartsWith,
        ]
        .into_iter()
        .find(|op| op.tag() == tag)
        .ok_or_else(invalid)
    }

    fn tag(self) -> u8 {
        match self {
            Self::And => 4,
            Self::Or => 5,
            Self::Equal => 8,
            Self::Unequal => 9,
            Self::Less => 10,
            Self::Greater => 11,
            Self::LessEqual => 12,
            Self::GreaterEqual => 13,
            Self::StartsWith => 41,
        }
    }
}

fn aligned(position: usize) -> Result<usize> {
    position
        .checked_next_multiple_of(std::mem::size_of::<u32>())
        .ok_or_else(invalid)
}

struct Item {
    start: usize,
    next: usize,
}
struct Writer<'a> {
    data: ProductionVec<'a, u8>,
    control: ProductionControl<'a>,
}

pub(crate) fn encode(text: &str, control: &ProductionControl<'_>) -> Result<Produced<Vec<u8>>> {
    let path = grammar::parse(text, control)?;
    let mut writer = Writer {
        data: ProductionVec::new(*control),
        control: *control,
    };
    let version = if path.strict { VERSION } else { VERSION | LAX };
    append(&mut writer.data, &version.to_le_bytes())?;
    writer.expression(&path, path.root)?;
    Ok(writer.data.finish()?)
}

impl Writer<'_> {
    fn space(&mut self, size: usize) -> Result<usize> {
        let position = self.data.len();
        pad_to(
            &mut self.data,
            position.checked_add(size).ok_or_else(invalid)?,
        )?;
        Ok(position)
    }

    fn start(&mut self, tag: u8) -> Result<Item> {
        self.control.check()?;
        let start = self.data.len();
        self.data.push_copy(tag)?;
        let padding = aligned(self.data.len())?;
        pad_to(&mut self.data, padding)?;
        Ok(Item {
            start,
            next: self.space(4)?,
        })
    }

    fn link(&mut self, item: &Item, slot: usize) -> Result<()> {
        let distance = i32::try_from(self.data.len() - item.start).map_err(|_| invalid())?;
        self.data.as_mut_slice()[slot..slot + 4].copy_from_slice(&distance.to_le_bytes());
        Ok(())
    }

    fn count(&mut self, n: usize) -> Result<()> {
        append(
            &mut self.data,
            &i32::try_from(n).map_err(|_| invalid())?.to_le_bytes(),
        )
    }

    fn text(&mut self, s: &str) -> Result<()> {
        self.count(s.len())?;
        append(&mut self.data, s.as_bytes())?;
        Ok(self.data.push_copy(0)?)
    }

    fn number(&mut self, text: &str) -> Result<()> {
        let n = DecimalValue::parse_with_control(text, &self.control)?.ok_or_else(invalid)?;
        let bytes =
            crate::catalog::node_tree::encode_numeric_datum_with_control(&n, &self.control)?;
        append(&mut self.data, &header(bytes.len())?)?;
        append(&mut self.data, &bytes)
    }

    fn index(&mut self, index: Index) -> Result<()> {
        if !index.last {
            self.start(NUMERIC)?;
            return self.number(&self.control.format(format_args!("{}", index.offset))?);
        }
        if index.offset == 0 {
            self.start(LAST)?;
            return Ok(());
        }
        let item = self.start(if index.offset < 0 { MINUS } else { PLUS })?;
        let args = self.space(8)?;
        self.link(&item, args)?;
        self.start(LAST)?;
        self.link(&item, args + 4)?;
        self.start(NUMERIC)?;
        self.number(
            &self
                .control
                .format(format_args!("{}", index.offset.unsigned_abs()))?,
        )
    }

    fn expression(&mut self, path: &Path, id: usize) -> Result<()> {
        let Expression { term, steps, .. } = &path.expressions[id];
        let mut item = match term {
            Term::Root => self.start(ROOT)?,
            Term::Current => self.start(CURRENT)?,
            Term::Literal(Node::Null) => self.start(NULL)?,
            Term::Literal(Node::Bool(value)) => {
                let item = self.start(BOOLEAN)?;
                self.data.push_copy(u8::from(*value))?;
                item
            }
            Term::Literal(Node::Number(n)) => {
                let item = self.start(NUMERIC)?;
                self.number(n)?;
                item
            }
            Term::Variable(s) | Term::Literal(Node::String(s)) => {
                let item = self.start(if matches!(term, Term::Variable(_)) {
                    VARIABLE
                } else {
                    STRING
                })?;
                self.text(s)?;
                item
            }
            Term::Literal(Node::Array(_) | Node::Object(_)) => return Err(invalid()),
            Term::Exists(child) | Term::Not(child) | Term::Unknown(child) => {
                let item = self.start(match term {
                    Term::Exists(_) => EXISTS,
                    Term::Not(_) => NOT,
                    _ => UNKNOWN,
                })?;
                self.child(&item, path, *child)?;
                item
            }
            Term::Binary { left, right, op } => {
                let item = self.start(op.tag())?;
                let args = self.space(8)?;
                self.link(&item, args)?;
                self.expression(path, *left)?;
                self.link(&item, args + 4)?;
                self.expression(path, *right)?;
                item
            }
        };
        for step in steps.iter() {
            self.link(&item, item.next)?;
            item = match step {
                Step::Member(s) => {
                    let item = self.start(KEY)?;
                    self.text(s)?;
                    item
                }
                Step::Members => self.start(MEMBERS)?,
                Step::Elements => self.start(ELEMENTS)?,
                Step::Filter(test) => {
                    let item = self.start(FILTER)?;
                    self.child(&item, path, *test)?;
                    item
                }
                Step::Indices(indices) => {
                    let item = self.start(INDICES)?;
                    self.count(indices.len())?;
                    let slots = self.space(indices.len().checked_mul(8).ok_or_else(invalid)?)?;
                    for (i, subscript) in indices.iter().enumerate() {
                        self.link(&item, slots + i * 8)?;
                        self.index(subscript.start)?;
                        if let Some(end) = subscript.end {
                            self.link(&item, slots + i * 8 + 4)?;
                            self.index(end)?;
                        }
                    }
                    item
                }
            };
        }
        Ok(())
    }

    fn child(&mut self, item: &Item, path: &Path, id: usize) -> Result<()> {
        let slot = self.space(4)?;
        self.link(item, slot)?;
        self.expression(path, id)
    }
}

// Only advance through the preorder stream. A link must designate the next unread item. No offset can revisit an ancestor, alias a sibling or skip a truncated payload.
struct Reader<'a, 'b> {
    bytes: &'a [u8],
    pos: usize,
    expressions: Values<Expression>,
    control: ProductionControl<'b>,
}

pub(crate) fn decode(bytes: &[u8], control: &ProductionControl<'_>) -> Result<Produced<String>> {
    let mut reader = Reader {
        bytes,
        pos: 0,
        expressions: Values::new(control),
        control: *control,
    };
    let version = reader.word()?;
    if version & !LAX != VERSION {
        return Err(invalid());
    }
    let root = reader.expression(0, false)?;
    if reader.pos != bytes.len() {
        return Err(invalid());
    }
    Path {
        root,
        expressions: reader.expressions,
        strict: version & LAX == 0,
    }
    .output(control)
}

impl<'a> Reader<'a, '_> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(count).ok_or_else(invalid)?;
        let bytes = self.bytes.get(self.pos..end).ok_or_else(invalid)?;
        self.pos = end;
        Ok(bytes)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn word(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| invalid())?,
        ))
    }
    fn count(&mut self) -> Result<usize> {
        usize::try_from(self.word()?).map_err(|_| invalid())
    }
    fn item(&mut self) -> Result<(u8, Item)> {
        self.control.check()?;
        let start = self.pos;
        let tag = self.byte()?;
        if self
            .take(aligned(self.pos)? - self.pos)?
            .iter()
            .any(|b| *b != 0)
        {
            return Err(invalid());
        }
        Ok((
            tag,
            Item {
                start,
                next: self.count()?,
            },
        ))
    }
    fn check_link(&self, item: &Item, distance: usize) -> Result<()> {
        if self.pos - item.start == distance {
            Ok(())
        } else {
            Err(invalid())
        }
    }
    fn text(&mut self) -> Result<Produced<String>> {
        let n = self.count()?;
        let bytes = self.take(n)?;
        if self.byte()? != 0 || bytes.contains(&0) {
            return Err(invalid());
        }
        Ok(self
            .control
            .copy_text(std::str::from_utf8(bytes).map_err(|_| invalid())?)?)
    }
    fn number(&mut self) -> Result<Produced<String>> {
        let n = self.count()?;
        if n & 3 != 0 {
            return Err(invalid());
        }
        let payload = self.take((n >> 2).checked_sub(4).ok_or_else(invalid)?)?;
        crate::catalog::node_tree::decode_numeric_datum_with_control(payload, &self.control)
    }

    fn index(&mut self) -> Result<Index> {
        let (tag, item) = self.item()?;
        if item.next != 0 {
            return Err(invalid());
        }
        let mut last = tag == LAST;
        let offset = match tag {
            LAST => 0,
            NUMERIC => self.number()?.parse().map_err(|_| invalid())?,
            PLUS | MINUS => {
                let left = self.count()?;
                let right = self.count()?;
                self.check_link(&item, left)?;
                if !matches!(self.item()?, (LAST, Item { next: 0, .. })) {
                    return Err(invalid());
                }
                self.check_link(&item, right)?;
                if !matches!(self.item()?, (NUMERIC, Item { next: 0, .. })) {
                    return Err(invalid());
                }
                let number = self.number()?.parse::<i64>().map_err(|_| invalid())?;
                if number < 0 {
                    return Err(invalid());
                }
                last = true;
                if tag == PLUS {
                    number
                } else {
                    -number
                }
            }
            _ => return Err(invalid()),
        };
        Ok(Index { last, offset })
    }

    fn indices(&mut self, item: &Item) -> Result<Step> {
        let count = self.count()?;
        if count == 0 {
            return Err(invalid());
        }
        let slots = self.take(count.checked_mul(8).ok_or_else(invalid)?)?;
        let mut indices = Values::new(&self.control);
        for pair in slots.chunks_exact(8) {
            let offset = |s: &[u8]| -> Result<usize> {
                usize::try_from(u32::from_le_bytes(s.try_into().map_err(|_| invalid())?))
                    .map_err(|_| invalid())
            };
            self.check_link(item, offset(&pair[..4])?)?;
            let start = self.index()?;
            let end = match offset(&pair[4..])? {
                0 => None,
                n => {
                    self.check_link(item, n)?;
                    Some(self.index()?)
                }
            };
            indices.push(Subscript { start, end }, &self.control)?;
        }
        Ok(Step::Indices(indices))
    }

    fn child(&mut self, item: &Item, level: usize, in_filter: bool) -> Result<usize> {
        let n = self.count()?;
        self.check_link(item, n)?;
        self.expression(level + 1, in_filter)
    }

    fn expression(&mut self, level: usize, in_filter: bool) -> Result<usize> {
        grammar::check_depth(level)?;
        let (tag, mut item) = self.item()?;
        let term = match tag {
            ROOT => Term::Root,
            CURRENT if in_filter => Term::Current,
            VARIABLE => Term::Variable(self.text()?),
            NULL => Term::Literal(Node::Null),
            BOOLEAN => Term::Literal(Node::Bool(match self.byte()? {
                0 => false,
                1 => true,
                _ => return Err(invalid()),
            })),
            STRING => Term::Literal(Node::String(self.text()?)),
            NUMERIC => Term::Literal(Node::Number(self.number()?)),
            EXISTS => Term::Exists(self.child(&item, level, in_filter)?),
            NOT => Term::Not(self.child(&item, level, in_filter)?),
            UNKNOWN => Term::Unknown(self.child(&item, level, in_filter)?),
            tag => {
                let op = Operator::from_tag(tag)?;
                let l = self.count()?;
                let r = self.count()?;
                self.check_link(&item, l)?;
                let left = self.expression(level + 1, in_filter)?;
                self.check_link(&item, r)?;
                let right = self.expression(level + 1, in_filter)?;
                Term::Binary { op, left, right }
            }
        };
        let id = grammar::insert(&mut self.expressions, term, &self.control)?;
        while item.next != 0 {
            self.check_link(&item, item.next)?;
            let tag;
            (tag, item) = self.item()?;
            let step = match tag {
                KEY => Step::Member(self.text()?),
                MEMBERS => Step::Members,
                ELEMENTS => Step::Elements,
                INDICES => self.indices(&item)?,
                FILTER => {
                    let predicate = self.child(&item, level, true)?;
                    if !self.expressions[predicate].predicate() {
                        return Err(invalid());
                    }
                    Step::Filter(predicate)
                }
                _ => return Err(invalid()),
            };
            self.expressions.as_mut_slice()[id]
                .steps
                .push(step, &self.control)?;
        }
        Ok(id)
    }
}
