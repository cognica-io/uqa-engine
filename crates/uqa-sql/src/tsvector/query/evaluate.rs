//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A phrase records the positions of its last lexeme. A negated result stores
//! the finite set of excluded positions. A stripped lexeme can match a word
//! but leaves a phrase undecidable, even under an inner negation.

use super::super::{Lexeme, LAST_POSITION};
use super::{Item, Operator, Parser, Result, Word};
use uqa_core::memory::{ProductionControl, ProductionSmallVec, ProductionVec};

struct Positions<'a> {
    values: ProductionVec<'a, u16>,
    negative: bool,
    width: i64,
}

impl<'a> Positions<'a> {
    fn empty(control: ProductionControl<'a>) -> Self {
        Self {
            values: ProductionVec::new(control),
            negative: false,
            width: 0,
        }
    }
    fn matches(&self) -> bool {
        self.negative || !self.values.is_empty()
    }

    fn combine(
        mut self,
        mut right: Self,
        op: Operator,
        control: ProductionControl<'a>,
    ) -> Result<Self> {
        let either = op == Operator::Or;
        let combine = |a: bool, b: bool| if either { a || b } else { a && b };
        if !combine(self.matches(), right.matches()) {
            return Ok(Self::empty(control));
        }
        if !self.matches() {
            self.width = 0;
        }
        if !right.matches() {
            right.width = 0;
        }
        let width = if let Operator::Phrase(distance) = op {
            self.width + right.width + i64::from(distance)
        } else {
            self.width.max(right.width)
        };
        let lshift = width - self.width;
        let rshift = if matches!(op, Operator::Phrase(_)) {
            0
        } else {
            width - right.width
        };
        let mut left_positions = self
            .values
            .iter()
            .map(|p| i64::from(*p) + lshift)
            .peekable();
        let mut right_positions = right
            .values
            .iter()
            .map(|p| i64::from(*p) + rshift)
            .peekable();
        // Away from both finite sets membership equals the default. Only
        // positions whose membership differs from it need to be retained.
        let negative = combine(self.negative, right.negative);
        let mut values = ProductionVec::new(control);
        loop {
            control.check()?;
            let pos = match (left_positions.peek(), right_positions.peek()) {
                (Some(l), Some(r)) => *l.min(r),
                (Some(p), None) | (None, Some(p)) => *p,
                (None, None) => break,
            };
            let left = left_positions.next_if_eq(&pos).is_some() != self.negative;
            let right_hit = right_positions.next_if_eq(&pos).is_some() != right.negative;
            if pos > 0 && combine(left, right_hit) != negative {
                // The high bits encode the weight. Retain only the position.
                values.push_copy((pos & i64::from(LAST_POSITION)) as u16)?;
            }
        }
        Ok(Self {
            values,
            negative,
            width,
        })
    }
}

// None within a phrase means that a matching lexeme has no position list.
struct Match<'a> {
    found: bool,
    at: Option<Positions<'a>>,
}

impl<'a> Match<'a> {
    fn boolean(found: bool) -> Self {
        Self { found, at: None }
    }
    fn positions(at: Option<Positions<'a>>) -> Self {
        Self {
            found: at.as_ref().is_some_and(Positions::matches),
            at,
        }
    }

    fn word(
        words: &[Lexeme],
        word: &Word,
        locations: bool,
        control: ProductionControl<'a>,
    ) -> Result<Self> {
        let start = words.partition_point(|w| w.text < word.text);
        let mut values = ProductionVec::new(control);
        for entry in &words[start..] {
            control.check()?;
            if entry.text != word.text
                && !(word.modifiers.prefix && entry.text.starts_with(&word.text))
            {
                break;
            }
            if entry.positions.is_empty() {
                return Ok(Self::boolean(true));
            }
            for &(pos, weight) in &entry.positions {
                control.check()?;
                if word.modifiers.weights == 0 || word.modifiers.weights & (1 << weight) != 0 {
                    if !locations {
                        return Ok(Self::boolean(true));
                    }
                    values.push_copy(pos)?;
                }
            }
        }
        if !locations {
            return Ok(Self::boolean(false));
        }
        let mut at = Positions::empty(control);
        if word.modifiers.prefix {
            crate::postgres_sort::sort_by(values.as_mut_slice(), &control, &|a, b| Ok(a.cmp(b)))?;
            for group in values.chunk_by(|a, b| a == b) {
                at.values.push_copy(group[0])?;
            }
        } else {
            at.values = values;
        }
        Ok(Self::positions(Some(at)))
    }

    fn negate(self, locations: bool) -> Self {
        if !locations {
            return Self::boolean(!self.found);
        }
        Self::positions(self.at.map(|mut at| {
            at.negative = !at.negative;
            at
        }))
    }

    fn combine(
        self,
        right: Self,
        op: Operator,
        locations: bool,
        control: ProductionControl<'a>,
    ) -> Result<Self> {
        if !locations && !matches!(op, Operator::Phrase(_)) {
            return Ok(Self::boolean(if op == Operator::Or {
                self.found || right.found
            } else {
                self.found && right.found
            }));
        }
        let at = match (self.at, right.at) {
            (Some(a), Some(b)) => Some(a.combine(b, op, control)?),
            (Some(a), None) | (None, Some(a)) if op != Operator::Or && !a.matches() => {
                Some(Positions::empty(control))
            }
            _ => None,
        };
        if locations {
            Ok(Self::positions(at))
        } else {
            Ok(Self::boolean(at.is_some_and(|v| v.matches())))
        }
    }
}

pub(crate) fn matches(vector: &str, query: &str, control: &ProductionControl<'_>) -> Result<bool> {
    let words = super::super::parse(vector, control)?;
    let items = Parser::parse(query, *control, super::QueryInput::Datum)?;
    let Some(root) = items.len().checked_sub(1) else {
        return Ok(false);
    };
    enum Step {
        Visit(usize, bool),
        Left(Operator, usize, bool),
        Apply(Operator, bool),
    }
    let mut work = ProductionSmallVec::<[Step; 8]>::new(*control);
    let mut results = ProductionSmallVec::<[Match<'_>; 2]>::new(*control);
    work.push(Step::Visit(root, false))?;
    while let Some(step) = work.pop() {
        control.check()?;
        match step {
            Step::Visit(index, locations) => match &items[index] {
                Item::Word(w) => results.push(Match::word(&words, w, locations, *control)?)?,
                Item::Operation { op, left, right } => {
                    if let Some(left) = *left {
                        work.push(Step::Left(*op, *right, locations))?;
                        work.push(Step::Visit(
                            left,
                            locations || matches!(op, Operator::Phrase(_)),
                        ))?;
                    } else {
                        work.push(Step::Apply(*op, locations))?;
                        work.push(Step::Visit(*right, locations))?;
                    }
                }
            },
            Step::Left(op, right, locations) => {
                if !locations
                    && results.last().is_some_and(|l| {
                        matches!((op, l.found), (Operator::And, false) | (Operator::Or, true))
                    })
                {
                    continue;
                }
                work.push(Step::Apply(op, locations))?;
                work.push(Step::Visit(
                    right,
                    locations || matches!(op, Operator::Phrase(_)),
                ))?;
            }
            Step::Apply(op, locations) => {
                let right = results.pop().expect("visited query operand");
                let result = if op == Operator::Not {
                    right.negate(locations)
                } else {
                    results
                        .pop()
                        .expect("visited binary operand")
                        .combine(right, op, locations, *control)?
                };
                results.push(result)?;
            }
        }
    }
    Ok(results.pop().is_some_and(|r| r.found))
}
