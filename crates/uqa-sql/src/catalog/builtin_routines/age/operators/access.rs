//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Graph scalar and container operations after signature resolution. Graph
//! entities expose properties, paths admit integer agtype elements and
//! comparisons preserve numeric annotations and graph identity.

use super::{agtype, Access, ProductionControl, SQLError, Value, T};
use agtype::arithmetic::list_index;

fn invalid(reason: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message: reason.into(),
    }
}

fn property<'a>(input: &'a Value, key: &Value, path: bool) -> Option<&'a Value> {
    if let Some(properties) = agtype::entity_properties(input) {
        let Value::Str(name) = key else { return None };
        return properties.get(name);
    }
    match (input, key) {
        (Value::Map(object), Value::Str(key)) => object.get(key),
        (Value::List(values), index) => {
            let index = match index {
                Value::Int(i) => *i,
                Value::Str(text) if path => text.parse().ok()?,
                _ => return None,
            };
            values.get(list_index(values.len(), index)?)
        }
        (_, Value::Int(0 | -1)) if !matches!(input, Value::Map(_) | Value::Null) && !path => {
            Some(input)
        }
        _ => None,
    }
}

fn contains(
    left: &Value,
    right: &Value,
    top_only: bool,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    control.check()?;
    let entry = |a: &Value, b: &Value| {
        if top_only {
            Ok(agtype::cmp(a, b).is_eq())
        } else {
            contains(a, b, false, control)
        }
    };
    match (left, right) {
        (Value::Map(a), Value::Map(b))
            if agtype::entity_kind(left).is_none() && agtype::entity_kind(right).is_none() =>
        {
            for (key, v) in b {
                control.check()?;
                let Some(existing) = a.get(key) else {
                    return Ok(false);
                };
                if !entry(existing, v)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Value::List(a), Value::List(b)) => {
            'items: for v in b {
                for existing in a {
                    control.check()?;
                    if entry(existing, v)? {
                        continue 'items;
                    }
                }
                return Ok(false);
            }
            Ok(true)
        }
        (Value::List(a), v) if !matches!(v, Value::Map(_)) => has_element(a, v, control),
        _ => Ok(agtype::cmp(left, right).is_eq()),
    }
}

fn has_element(
    values: &[Value],
    element: &Value,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    for v in values {
        control.check()?;
        if agtype::cmp(v, element).is_eq() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn exists(left: &Value, key: &Value, control: &ProductionControl<'_>) -> Result<bool, SQLError> {
    if let Some(properties) = agtype::entity_properties(left) {
        return Ok(matches!(key,Value::Str(s) if properties.contains_key(s)));
    }
    match left {
        Value::Map(object) => Ok(matches!(key,Value::Str(s) if object.contains_key(s))),
        Value::List(items) => has_element(items, key, control),
        _ => Ok(agtype::cmp(left, key).is_eq()),
    }
}

impl Access {
    fn select<'a>(
        self,
        left: &'a Value,
        right: &Value,
        control: &ProductionControl<'_>,
    ) -> Result<Option<&'a Value>, SQLError> {
        if matches!(self, Self::Path | Self::PathText) {
            let Value::List(path) = right else {
                return Err(invalid("right operand must be an array"));
            };
            let mut current = left;
            for step in path {
                control.check()?;
                let Some(next) = property(current, step, true) else {
                    return Ok(None);
                };
                current = next;
            }
            Ok(Some(current))
        } else {
            Ok(property(left, right, false))
        }
    }

    pub(super) fn apply(
        self,
        left: &Value,
        right: &Value,
        control: &ProductionControl<'_>,
    ) -> Result<Value, SQLError> {
        use Access as A;
        control.check()?;
        Ok(match self {
            A::Key
            | A::KeyText
            | A::Field
            | A::FieldText
            | A::Index
            | A::IndexText
            | A::Path
            | A::PathText => {
                let Some(out) = self.select(left, right, control)? else {
                    return Ok(Value::Null);
                };
                if self.output() == T::Text {
                    agtype::Typecast::SQL(T::Text).apply(out.clone())?
                } else {
                    Value::Str(agtype::render(out))
                }
            }
            A::Contains | A::ContainsTop | A::ContainedBy | A::ContainedByTop => {
                let (a, b) = if matches!(self, A::ContainedBy | A::ContainedByTop) {
                    (right, left)
                } else {
                    (left, right)
                };
                Value::Bool(contains(
                    a,
                    b,
                    matches!(self, A::ContainsTop | A::ContainedByTop),
                    control,
                )?)
            }
            A::KeyExists | A::Exists => Value::Bool(exists(left, right, control)?),
            A::AllKeys | A::All | A::AnyKey | A::Any => {
                let every = matches!(self, A::AllKeys | A::All);
                if !matches!(left, Value::Map(_) | Value::List(_))
                    && matches!(self, A::All | A::Any)
                {
                    return Err(invalid("scalar object must be a vertex or edge"));
                }
                let keys = match right {
                    Value::Array(values) => values.elements(),
                    Value::List(values) => values.as_slice(),
                    _ => return Err(invalid("invalid agtype value for right operand")),
                };
                for key in keys {
                    control.check()?;
                    if !matches!(key, Value::Null) && exists(left, key, control)? != every {
                        return Ok(Value::Bool(!every));
                    }
                }
                Value::Bool(every)
            }
            A::Concat => Value::Str(agtype::render(&agtype::arithmetic::concatenate(
                left, right,
            )?)),
            A::Match => {
                if matches!(left, Value::Null) || matches!(right, Value::Null) {
                    return Ok(Value::Null);
                }
                let (Value::Str(input), Value::Str(pattern)) = (left, right) else {
                    return Err(invalid("agtype string values expected"));
                };
                let found = crate::expr::matches_anywhere(
                    input,
                    pattern,
                    uqa_pg_regex::REG_ADVANCED,
                    (crate::catalog::collations::DEFAULT_COLLATION_OID as u32).into(),
                    control,
                )?;
                Value::Str(agtype::render(&found))
            }
        })
    }
}
