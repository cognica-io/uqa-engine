//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL/JSON path input, canonical output and evaluation use one admitted program.

use super::{field_index, inline, input, parsed, text_value, typed, writer, Node, Values};
use crate::error::{Result, SQLError};
use crate::expr::conversion::value_to_string_with_control;
use uqa_core::memory::{Produced, ProductionControl, ProductionString};
use uqa_core::Value;

pub(super) mod datum;
mod grammar;
mod output;

struct Path {
    strict: bool,
    expressions: Values<Expression>,
    root: usize,
}

struct Expression {
    term: Term,
    steps: Values<Step>,
    depth: usize,
}

enum Term {
    Root,
    Current,
    Variable(Produced<String>),
    Literal(Node),
    Binary {
        left: usize,
        op: Operator,
        right: usize,
    },
    Exists(usize),
    Not(usize),
    Unknown(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operator {
    Equal,
    Unequal,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
    StartsWith,
    And,
    Or,
}

enum Step {
    Member(Produced<String>),
    Members,
    Elements,
    Indices(Values<Subscript>),
    Filter(usize),
}

struct Subscript {
    start: Index,
    end: Option<Index>,
}

#[derive(Clone, Copy)]
struct Index {
    last: bool,
    offset: i64,
}

fn error(state: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: state.into(),
        message: message.into(),
    }
}

impl Expression {
    fn predicate(&self) -> bool {
        self.steps.is_empty()
            && matches!(
                self.term,
                Term::Binary { .. } | Term::Not(_) | Term::Exists(_) | Term::Unknown(_)
            )
    }
}

pub(in crate::expr) fn cast_path(
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let text = value_to_string_with_control(value, control)?;
    let path = grammar::parse(&text, control)?;
    text_value(path.output(control)?, None, control)
}

mod execution;

use super::members;
use crate::{
    ast::FunctionBinding,
    catalog::builtin_routines::{JSONFunction, JSONOperation, JSONPathOperation as Operation},
};
use execution::{Evaluation, Selection};

struct Arguments<'a> {
    target: &'a Value,
    path: &'a Value,
    vars: Option<&'a Value>,
    silent: bool,
}

impl<'a> Arguments<'a> {
    fn new(values: [Option<&'a Value>; 4], operator: bool) -> Result<Option<Self>> {
        let [Some(target), Some(path), vars, silent] = values else {
            return Err(SQLError::TypeMismatch(
                "jsonpath requires target and path".into(),
            ));
        };
        if values.iter().any(|v| matches!(v, Some(Value::Null))) {
            return Ok(None);
        }
        let silent = if let Some(value) = silent {
            let Value::Bool(silent) = crate::expr::casting::cast_boolean(value)? else {
                return Err(SQLError::TypeMismatch("silent requires a boolean".into()));
            };
            silent
        } else {
            operator
        };
        Ok(Some(Self {
            target,
            path,
            vars,
            silent,
        }))
    }

    fn for_call(
        function: JSONFunction,
        binding: Option<&FunctionBinding>,
        args: &'a [(Option<String>, Value)],
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>> {
        let entry = function.entry;
        let bad_call = || crate::expr::unknown_function_error(entry.name, args);
        let mut slots = [None; 4];
        if let Some(invocation) = binding.and_then(|b| b.invocation.as_deref()) {
            if invocation.argument_positions.len() != args.len() {
                return Err(bad_call());
            }
            for (&slot, (_, value)) in invocation.argument_positions.iter().zip(args) {
                *slots.get_mut(slot).ok_or_else(bad_call)? = Some(value);
            }
        } else if function.operator {
            let [(None, left), (None, right)] = args else {
                return Err(bad_call());
            };
            slots = [Some(left), Some(right), None, None];
        } else {
            let selected =
                crate::expr::call_dispatch::select_slots(args, entry.argument_names, control)?
                    .ok_or_else(bad_call)?;
            slots.copy_from_slice(&selected);
        }
        Self::new(slots, function.operator)
    }

    fn execute<T>(
        &self,
        control: &ProductionControl<'_>,
        finish: impl FnOnce(Selection<'_>) -> Result<T>,
    ) -> Result<T> {
        let root = input(self.target, control)?;
        let source = value_to_string_with_control(self.path, control)?;
        let path = grammar::parse(&source, control)?;
        let vars = self.vars.map(|value| input(value, control)).transpose()?;
        if !matches!(vars, None | Some(Node::Object(_))) {
            return Err(SQLError::Diagnostic {
                sqlstate: "22023".into(),
                message: "\"vars\" argument is not an object".into(),
                detail: Some(
                    "Jsonpath parameters should be encoded as key-value pairs of \"vars\" object."
                        .into(),
                ),
                hint: None,
            });
        }
        let evaluation = Evaluation {
            path: &path,
            root: &root,
            vars: vars.as_ref(),
            control,
            truth: &[Node::Bool(false), Node::Bool(true), Node::Null],
        };
        let mut selection = evaluation.select(path.root, &root)?;
        if !self.silent {
            if let Some(e) = selection.error.take() {
                return Err(e);
            }
        }
        finish(selection)
    }
}

pub(in crate::expr) fn path_scalar(
    name: &str,
    binding: Option<&FunctionBinding>,
    args: &[(Option<String>, Value)],
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    let function = JSONFunction::for_call(name, binding)?;
    let JSONOperation::Path(op) = function.operation else {
        return None;
    };
    Some(
        Arguments::for_call(function, binding, args, control)
            .and_then(|call| scalar(op, call, control)),
    )
}

pub(in crate::expr) fn positional(
    op: Operation,
    operator: bool,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if args.len() > 4 || operator && args.len() != 2 {
        return Err(SQLError::TypeMismatch(
            "invalid jsonpath argument count".into(),
        ));
    }
    let call = Arguments::new(std::array::from_fn(|i| args.get(i)), operator)?;
    scalar(op, call, control)
}

fn scalar(
    op: Operation,
    call: Option<Arguments<'_>>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    let Some(args) = call else {
        return inline(Value::Null, control);
    };
    args.execute(control, |selection| {
        let items = selection.items;
        match op {
            Operation::Exists => {
                if selection.error.is_some() {
                    inline(Value::Null, control)
                } else {
                    inline(Value::Bool(!items.is_empty()), control)
                }
            }
            Operation::Match => match &items[..] {
                [Node::Bool(value)] => inline(Value::Bool(*value), control),
                [Node::Null] => inline(Value::Null, control),
                _ if args.silent => inline(Value::Null, control),
                _ => Err(error("22038", "single boolean result is expected")),
            },
            Operation::QueryArray => {
                let mut out = ProductionString::new(*control);
                writer::write_array(items.iter().copied(), true, true, &mut out, control)?;
                text_value(out.finish()?, Some(true), control)
            }
            Operation::QueryFirst => match items.first() {
                Some(node) => typed(node, true, control),
                None => inline(Value::Null, control),
            },
            Operation::Query => Err(crate::semantics::sets::placement::set_valued_call_error()),
        }
    })
}

/// Materialize the rows of the selected JSON signature under the caller's memory allowance.
pub fn json_function_rows(
    function: JSONFunction,
    binding: Option<&FunctionBinding>,
    args: &[(Option<String>, Value)],
    control: &ProductionControl<'_>,
) -> Result<impl Iterator<Item = Produced<Vec<Value>>> + Send + 'static> {
    control.check()?;
    let rows = if let JSONOperation::Path(Operation::Query) = function.operation {
        let mut rows = members::Rows::new(control);
        if let Some(call) = Arguments::for_call(function, binding, args, control)? {
            call.execute(control, |selection| {
                for item in selection.items.iter() {
                    members::push(&mut rows, None, Some(typed(item, true, control)?), control)?;
                }
                Ok(())
            })?;
        }
        rows
    } else {
        let [(_, value)] = args else {
            return Err(crate::expr::unknown_function_error(
                function.entry.name,
                args,
            ));
        };
        members::member_rows(function, value, control)?
    };
    Ok(rows.into_owned_iter())
}

#[cfg(test)]
mod tests;
