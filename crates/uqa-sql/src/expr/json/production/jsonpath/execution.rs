//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select borrowed JSON values from the document, variables or path literals.
//! An error inside a predicate yields SQL/JSON unknown. Resource failures and missing variables always escape.

use super::{
    error, field_index, writer, Index, Node, Operator, Path, ProductionControl, Result, SQLError,
    Step, Subscript, Term, Values,
};
use std::cmp::Ordering;
use std::ops::ControlFlow::{self, Break, Continue};
use uqa_core::DecimalValue;

pub(super) struct Evaluation<'a, 'b, 'c> {
    pub(super) path: &'a Path,
    pub(super) root: &'a Node,
    pub(super) vars: Option<&'a Node>,
    pub(super) control: &'b ProductionControl<'c>,
    pub(super) truth: &'a [Node; 3],
}

pub(super) struct Selection<'a> {
    pub(super) items: Values<&'a Node>,
    pub(super) error: Option<SQLError>,
}

impl<'a> Evaluation<'a, '_, '_> {
    pub(super) fn select(&self, id: usize, current: &'a Node) -> Result<Selection<'a>> {
        self.control.check()?;
        let expr = &self.path.expressions[id];
        let first = match &expr.term {
            Term::Root => self.root,
            Term::Current => current,
            Term::Variable(name) => {
                let value = if let Some(Node::Object(fields)) = self.vars {
                    field_index(fields, name, self.control)?.map(|i| &fields[i].value)
                } else {
                    None
                };
                value.ok_or_else(|| {
                    error(
                        "42704",
                        format!("could not find jsonpath variable \"{}\"", name.as_str()),
                    )
                })?
            }
            Term::Literal(value) => value,
            predicate => {
                &self.truth[match self.predicate(predicate, current)? {
                    Some(true) => 1,
                    Some(false) => 0,
                    None => 2,
                }]
            }
        };
        let mut items = Values::new(self.control);
        items.push(first, self.control)?;
        for (i, step) in expr.steps.iter().enumerate() {
            let mut next = Values::new(self.control);
            for item in items.iter() {
                if let Break(e) = self.apply(item, step, &mut next)? {
                    if i + 1 != expr.steps.len() {
                        next = Values::new(self.control);
                    }
                    return Ok(Selection {
                        items: next,
                        error: Some(e),
                    });
                }
            }
            items = next;
        }
        Ok(Selection { items, error: None })
    }

    fn apply(
        &self,
        item: &'a Node,
        step: &Step,
        next: &mut Values<&'a Node>,
    ) -> Result<ControlFlow<SQLError>> {
        self.control.check()?;
        match step {
            Step::Elements | Step::Indices(_) => {
                let values = match item {
                    Node::Array(values) => &values[..],
                    _ if !self.path.strict => std::slice::from_ref(item),
                    _ => {
                        return Ok(Break(error(
                            "22039",
                            if matches!(step, Step::Elements) {
                                "jsonpath wildcard array accessor can only be applied to an array"
                            } else {
                                "jsonpath array accessor can only be applied to an array"
                            },
                        )))
                    }
                };
                if let Step::Indices(ranges) = step {
                    return self.indices(values, ranges, next);
                }
                for value in values {
                    next.push(value, self.control)?;
                }
            }
            Step::Filter(test) => {
                for value in self.unwrap(item) {
                    if self.condition(*test, value)? == Some(true) {
                        next.push(value, self.control)?;
                    }
                }
            }
            Step::Member(_) | Step::Members => {
                for value in self.unwrap(item) {
                    self.control.check()?;
                    if let Node::Object(fields) = value {
                        if let Step::Member(name) = step {
                            if let Some(index) = field_index(fields, name, self.control)? {
                                next.push(&fields[index].value, self.control)?;
                            } else if self.path.strict {
                                return Ok(Break(error(
                                    "2203A",
                                    format!(
                                        "JSON object does not contain key \"{}\"",
                                        name.as_str()
                                    ),
                                )));
                            }
                        } else {
                            for (_, field) in &writer::ordered(fields, true, self.control)?.entries
                            {
                                next.push(&field.value, self.control)?;
                            }
                        }
                    } else if self.path.strict {
                        return Ok(Break(error(
                            if matches!(step, Step::Members) {
                                "2203C"
                            } else {
                                "2203A"
                            },
                            if matches!(step, Step::Members) {
                                "jsonpath wildcard member accessor can only be applied to an object"
                            } else {
                                "jsonpath member accessor can only be applied to an object"
                            },
                        )));
                    }
                }
            }
        }
        Ok(Continue(()))
    }

    fn unwrap(&self, item: &'a Node) -> &'a [Node] {
        if let Node::Array(inner) = item {
            if !self.path.strict {
                return inner;
            }
        }
        std::slice::from_ref(item)
    }

    fn indices(
        &self,
        values: &'a [Node],
        ranges: &[Subscript],
        next: &mut Values<&'a Node>,
    ) -> Result<ControlFlow<SQLError>> {
        let last = i64::try_from(values.len()).expect("JSON array length fits i64") - 1;
        let index = |i: Index| {
            if i.last {
                last.saturating_add(i.offset)
            } else {
                i.offset
            }
        };
        for range in ranges {
            self.control.check()?;
            let start = index(range.start);
            let end = range.end.map_or(start, index);
            if self.path.strict && (start < 0 || end > last || start > end) {
                return Ok(Break(error(
                    "22033",
                    "jsonpath array subscript is out of bounds",
                )));
            }
            for i in start.max(0)..=end.min(last) {
                next.push(
                    &values[usize::try_from(i).expect("clamped JSON subscript")],
                    self.control,
                )?;
            }
        }
        Ok(Continue(()))
    }

    fn condition(&self, id: usize, current: &'a Node) -> Result<Option<bool>> {
        self.control.check()?;
        self.predicate(&self.path.expressions[id].term, current)
    }

    fn predicate(&self, term: &'a Term, current: &'a Node) -> Result<Option<bool>> {
        match *term {
            Term::Exists(id) => {
                let values = self.select(id, current)?;
                Ok(values.error.is_none().then_some(!values.items.is_empty()))
            }
            Term::Not(id) => Ok(self.condition(id, current)?.map(|v| !v)),
            Term::Unknown(id) => Ok(Some(self.condition(id, current)?.is_none())),
            Term::Binary {
                left,
                op: op @ (Operator::And | Operator::Or),
                right,
            } => {
                let decisive = op == Operator::Or;
                let left = self.condition(left, current)?;
                if left == Some(decisive) {
                    return Ok(left);
                }
                let right = self.condition(right, current)?;
                Ok(if right == Some(decisive) {
                    right
                } else {
                    left.and(right)
                })
            }
            Term::Binary { left, op, right } => {
                let left = self.select(left, current)?;
                let right = self.select(right, current)?;
                if left.error.is_some() || right.error.is_some() {
                    return Ok(None);
                }
                self.compare_sequences(&left.items, op, &right.items)
            }
            _ => Err(SQLError::Internal("expected a jsonpath predicate".into())),
        }
    }

    fn compare_sequences(
        &self,
        left: &[&'a Node],
        op: Operator,
        right: &[&'a Node],
    ) -> Result<Option<bool>> {
        let mut result = Some(false);
        for a in left.iter().flat_map(|node| self.unwrap(node)) {
            self.control.check()?;
            for b in right.iter().flat_map(|node| self.unwrap(node)) {
                self.control.check()?;
                match compare(a, b, op, self.control)? {
                    Some(true) if !self.path.strict => return Ok(Some(true)),
                    Some(true) => result = Some(true),
                    None if self.path.strict => return Ok(None),
                    None => result = None,
                    Some(false) => {}
                }
            }
        }
        Ok(result)
    }
}

fn compare(
    a: &Node,
    b: &Node,
    op: Operator,
    control: &ProductionControl<'_>,
) -> Result<Option<bool>> {
    if op == Operator::StartsWith {
        return match (a, b) {
            (Node::String(a), Node::String(b)) => {
                Ok(Some(if let Some(prefix) = a.get(..b.len()) {
                    writer::compare_keys(prefix, b, control)?.is_eq()
                } else {
                    false
                }))
            }
            _ => Ok(None),
        };
    }
    let order = match (a, b) {
        (Node::Null, Node::Null) => Ordering::Equal,
        (Node::Null, _) | (_, Node::Null) => return Ok(Some(op == Operator::Unequal)),
        (Node::Bool(a), Node::Bool(b)) => a.cmp(b),
        (Node::String(a), Node::String(b)) => writer::compare_keys(a, b, control)?,
        (Node::Number(a), Node::Number(b)) => {
            let decimal = |n: &str| -> Result<_> {
                DecimalValue::parse_with_control(n, control)?
                    .ok_or_else(|| crate::expr::out_of_range("numeric"))
            };
            let left = decimal(a)?;
            let right = decimal(b)?;
            left.cmp_with_control(&right, control)?
        }
        _ => return Ok(None),
    };
    Ok(Some(match op {
        Operator::Equal => order.is_eq(),
        Operator::Unequal => order.is_ne(),
        Operator::Less => order.is_lt(),
        Operator::Greater => order.is_gt(),
        Operator::LessEqual => order.is_le(),
        Operator::GreaterEqual => order.is_ge(),
        _ => unreachable!("non-comparison operator"),
    }))
}
