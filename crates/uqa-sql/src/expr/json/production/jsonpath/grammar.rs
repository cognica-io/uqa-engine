//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parse the selector and predicate grammar once for both input and execution.

use super::{
    error, parsed, Expression, Index, Node, Operator, Path, Produced, ProductionControl, Result,
    SQLError, Step, Subscript, Term, Values,
};
use uqa_core::json::{JSONStringPolicy, SERDE_CONTAINER_LIMIT};

pub(super) fn parse(text: &str, control: &ProductionControl<'_>) -> Result<Path> {
    let mut reader = Reader {
        rest: text,
        control,
        expressions: Values::new(control),
        in_filter: 0,
    };
    reader.space()?;
    let strict = reader.word("strict");
    if !strict {
        reader.word("lax");
    }
    let root = reader.expression(0, 0)?;
    if !reader.rest.is_empty() {
        return Err(reader.syntax());
    }
    Ok(Path {
        strict,
        expressions: reader.expressions,
        root,
    })
}

struct Reader<'s, 'a, 'b> {
    rest: &'s str,
    control: &'a ProductionControl<'b>,
    expressions: Values<Expression>,
    in_filter: usize,
}

impl Reader<'_, '_, '_> {
    fn space(&mut self) -> Result<()> {
        self.control.check()?;
        while let Some(c) = self.rest.chars().next() {
            if !c.is_ascii_whitespace() {
                break;
            }
            self.rest = &self.rest[c.len_utf8()..];
            if self.rest.len().is_multiple_of(4096) {
                self.control.check()?;
            }
        }
        Ok(())
    }

    fn take(&mut self, token: &str) -> bool {
        if let Some(rest) = self.rest.strip_prefix(token) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn word(&mut self, keyword: &str) -> bool {
        if let Some((key, rest)) = self.rest.split_at_checked(keyword.len()) {
            if key.eq_ignore_ascii_case(keyword) && !rest.starts_with(identifier) {
                self.rest = rest;
                return true;
            }
        }
        false
    }

    fn syntax(&self) -> SQLError {
        match self.rest.chars().next() {
            Some(c) => error(
                "42601",
                format!("syntax error at or near \"{c}\" of jsonpath input"),
            ),
            None => error("42601", "syntax error at end of jsonpath input"),
        }
    }

    fn require(&mut self, token: &str) -> Result<()> {
        self.space()?;
        if self.take(token) {
            Ok(())
        } else {
            Err(self.syntax())
        }
    }

    fn expression(&mut self, minimum: u8, level: usize) -> Result<usize> {
        check_depth(level)?;
        self.space()?;
        let mut left = self.atom(level)?;
        loop {
            self.space()?;
            let original = self.rest;
            if self.word("is") {
                self.space()?;
                if !self.word("unknown") || !self.expressions[left].predicate() {
                    return Err(self.syntax());
                }
                left = self.insert(Term::Unknown(left), level)?;
                continue;
            }
            let Some(op) = self.operator()? else { break };
            if op.precedence() < minimum {
                self.rest = original;
                break;
            }
            let right = self.expression(op.precedence() + 1, level + 1)?;
            let logical = matches!(op, Operator::And | Operator::Or);
            if [left, right]
                .iter()
                .any(|id| self.expressions[*id].predicate() != logical)
            {
                return Err(self.syntax());
            }
            left = self.insert(Term::Binary { left, op, right }, level)?;
        }
        Ok(left)
    }

    fn operator(&mut self) -> Result<Option<Operator>> {
        if self.take("<>") {
            return Ok(Some(Operator::Unequal));
        }
        for op in [
            Operator::Or,
            Operator::And,
            Operator::Equal,
            Operator::Unequal,
            Operator::GreaterEqual,
            Operator::LessEqual,
            Operator::Less,
            Operator::Greater,
        ] {
            if self.take(op.token()) {
                return Ok(Some(op));
            }
        }
        if self.word("starts") {
            self.space()?;
            if !self.word("with") {
                return Err(self.syntax());
            }
            return Ok(Some(Operator::StartsWith));
        }
        Ok(None)
    }

    fn atom(&mut self, level: usize) -> Result<usize> {
        let term = if self.take("$") {
            if self.rest.starts_with(identifier) || self.rest.starts_with('"') {
                Term::Variable(self.key()?)
            } else {
                Term::Root
            }
        } else if self.take("@") {
            if self.in_filter == 0 {
                return Err(error("42601", "@ is not allowed in root expressions"));
            }
            Term::Current
        } else if self.word("exists") {
            Term::Exists(self.group(level)?)
        } else if self.take("!") {
            self.space()?;
            let id = if self.rest.starts_with('(') {
                self.group(level)?
            } else {
                if !self.word("exists") {
                    return Err(self.syntax());
                }
                let inner = self.group(level)?;
                self.insert(Term::Exists(inner), level)?
            };
            if !self.expressions[id].predicate() {
                return Err(self.syntax());
            }
            Term::Not(id)
        } else if self.rest.starts_with('(') {
            let id = self.group(level)?;
            self.steps(id, level)?;
            return Ok(id);
        } else {
            Term::Literal(self.literal()?)
        };
        self.insert(term, level)
    }

    fn group(&mut self, level: usize) -> Result<usize> {
        self.require("(")?;
        let id = self.expression(0, level + 1)?;
        self.require(")")?;
        Ok(id)
    }

    fn insert(&mut self, term: Term, level: usize) -> Result<usize> {
        let id = insert(&mut self.expressions, term, self.control)?;
        self.steps(id, level)?;
        Ok(id)
    }

    fn steps(&mut self, id: usize, level: usize) -> Result<()> {
        loop {
            self.space()?;
            let step = if self.take(".") {
                self.space()?;
                if self.take("*") {
                    Step::Members
                } else {
                    Step::Member(self.key()?)
                }
            } else if self.take("[") {
                self.space()?;
                let step = if self.take("*") {
                    Step::Elements
                } else {
                    self.indices()?
                };
                self.require("]")?;
                step
            } else if self.take("?") {
                self.in_filter += 1;
                self.require("(")?;
                let test = self.expression(0, level + 1)?;
                self.in_filter -= 1;
                if !self.expressions[test].predicate() {
                    return Err(self.syntax());
                }
                self.require(")")?;
                let depth = self.expressions[test].depth + 1;
                check_depth(depth)?;
                let expr = &mut self.expressions.as_mut_slice()[id];
                expr.depth = expr.depth.max(depth);
                Step::Filter(test)
            } else {
                break;
            };
            self.expressions.as_mut_slice()[id]
                .steps
                .push(step, self.control)?;
        }
        Ok(())
    }

    fn indices(&mut self) -> Result<Step> {
        let mut indices = Values::new(self.control);
        loop {
            let start = self.index()?;
            self.space()?;
            let end = if self.word("to") {
                Some(self.index()?)
            } else {
                None
            };
            indices.push(Subscript { start, end }, self.control)?;
            self.space()?;
            if !self.take(",") {
                break;
            }
        }
        Ok(Step::Indices(indices))
    }

    fn index(&mut self) -> Result<Index> {
        self.space()?;
        let last = self.word("last");
        self.space()?;
        let negative = self.take("-");
        if !negative && !self.take("+") && last {
            return Ok(Index { last, offset: 0 });
        }
        self.space()?;
        let mut number = 0_i64;
        let start = self.rest;
        while let Some(digit) = self.rest.as_bytes().first().filter(|c| c.is_ascii_digit()) {
            number = number
                .checked_mul(10)
                .and_then(|n| n.checked_add(i64::from(digit - b'0')))
                .ok_or_else(|| crate::expr::out_of_range("integer"))?;
            self.rest = &self.rest[1..];
            self.control.check()?;
        }
        if start.len() == self.rest.len() {
            return Err(self.syntax());
        }
        Ok(Index {
            last,
            offset: if negative { -number } else { number },
        })
    }

    fn key(&mut self) -> Result<Produced<String>> {
        if self.rest.starts_with('"') {
            let Node::String(value) = self.literal()? else {
                return Err(self.syntax());
            };
            return Ok(value);
        }
        let start = self.rest;
        for ch in start.chars() {
            if !identifier(ch) {
                break;
            }
            self.control.check()?;
            self.rest = &self.rest[ch.len_utf8()..];
        }
        if self.rest.len() == start.len() {
            return Err(self.syntax());
        }
        Ok(self
            .control
            .copy_text(&start[..start.len() - self.rest.len()])?)
    }

    fn literal(&mut self) -> Result<Node> {
        let start = self.rest;
        if self.take("\"") {
            while !self.rest.is_empty() {
                self.control.check()?;
                if self.take("\"") {
                    break;
                }
                self.take("\\");
                let ch = self.rest.chars().next().ok_or_else(|| self.syntax())?;
                self.rest = &self.rest[ch.len_utf8()..];
            }
        } else {
            while let Some(c) = self.rest.as_bytes().first() {
                if !c.is_ascii_alphanumeric() && !matches!(c, b'.' | b'+' | b'-') {
                    break;
                }
                self.control.check()?;
                self.rest = &self.rest[1..];
            }
        }
        let token = &start[..start.len() - self.rest.len()];
        parsed::parse_optional(token, JSONStringPolicy::NulFreeText, self.control)?
            .ok_or_else(|| self.syntax())
    }
}

fn identifier(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || !ch.is_ascii()
}

pub(super) fn check_depth(depth: usize) -> Result<()> {
    if depth > SERDE_CONTAINER_LIMIT {
        return Err(error("54001", "stack depth limit exceeded"));
    }
    Ok(())
}

pub(super) fn insert(
    expressions: &mut Values<Expression>,
    term: Term,
    control: &ProductionControl<'_>,
) -> Result<usize> {
    let height = |id: usize| expressions[id].depth + 1;
    let depth = match term {
        Term::Binary { left, right, .. } => height(left).max(height(right)),
        Term::Exists(id) | Term::Not(id) | Term::Unknown(id) => height(id),
        _ => 0,
    };
    check_depth(depth)?;
    let id = expressions.len();
    expressions.push(
        Expression {
            term,
            steps: Values::new(control),
            depth,
        },
        control,
    )?;
    Ok(id)
}
