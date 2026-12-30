//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Canonical jsonpath text. A filter's own parentheses delimit its predicate.

use super::{
    writer, Index, Operator, Path, Produced, ProductionControl, ProductionString, Result, Step,
    Term,
};

impl Operator {
    pub(super) fn precedence(self) -> u8 {
        match self {
            Self::Or => 1,
            Self::And => 2,
            _ => 3,
        }
    }

    pub(super) fn token(self) -> &'static str {
        match self {
            Self::Or => "||",
            Self::And => "&&",
            Self::Equal => "==",
            Self::Unequal => "!=",
            Self::Less => "<",
            Self::LessEqual => "<=",
            Self::Greater => ">",
            Self::GreaterEqual => ">=",
            Self::StartsWith => "starts with",
        }
    }
}

impl Path {
    pub(super) fn output(&self, control: &ProductionControl<'_>) -> Result<Produced<String>> {
        let mut out = ProductionString::new(*control);
        if self.strict {
            out.push_str("strict ")?;
        }
        self.write(self.root, u8::MAX, &mut out, control)?;
        Ok(out.finish()?)
    }

    fn write(
        &self,
        id: usize,
        precedence: u8,
        out: &mut ProductionString<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        control.check()?;
        let expr = &self.expressions[id];
        match &expr.term {
            Term::Root => out.push('$')?,
            Term::Current => out.push('@')?,
            Term::Variable(name) => {
                out.push('$')?;
                writer::write_string(name, out, control)?;
            }
            Term::Literal(value) => writer::write(value, writer::Style::Canonical, out, control)?,
            Term::Binary { left, op, right } => {
                let parens = precedence > op.precedence() || !expr.steps.is_empty();
                if parens {
                    out.push('(')?;
                }
                self.write(*left, op.precedence(), out, control)?;
                out.push(' ')?;
                out.push_str(op.token())?;
                out.push(' ')?;
                self.write(*right, op.precedence(), out, control)?;
                if parens {
                    out.push(')')?;
                }
            }
            Term::Exists(child) | Term::Not(child) | Term::Unknown(child) => {
                match expr.term {
                    Term::Exists(_) => out.push_str("exists ")?,
                    Term::Not(_) => out.push('!')?,
                    _ => {}
                }
                out.push('(')?;
                self.write(*child, 0, out, control)?;
                out.push(')')?;
                if matches!(expr.term, Term::Unknown(_)) {
                    out.push_str(" is unknown")?;
                }
            }
        }
        for step in expr.steps.iter() {
            control.check()?;
            match step {
                Step::Member(name) => {
                    out.push('.')?;
                    writer::write_string(name, out, control)?;
                }
                Step::Members => out.push_str(".*")?,
                Step::Elements => out.push_str("[*]")?,
                Step::Indices(subscripts) => {
                    out.push('[')?;
                    for (i, sub) in subscripts.iter().enumerate() {
                        if i != 0 {
                            out.push(',')?;
                        }
                        sub.start.write(out, control)?;
                        if let Some(end) = sub.end {
                            out.push_str(" to ")?;
                            end.write(out, control)?;
                        }
                    }
                    out.push(']')?;
                }
                Step::Filter(test) => {
                    out.push_str("?(")?;
                    self.write(*test, 0, out, control)?;
                    out.push(')')?;
                }
            }
        }
        Ok(())
    }
}

impl Index {
    fn write(self, out: &mut ProductionString<'_>, control: &ProductionControl<'_>) -> Result<()> {
        control.check()?;
        if self.last {
            out.push_str("last")?;
            if self.offset == 0 {
                return Ok(());
            }
            out.push_str(if self.offset < 0 { " - " } else { " + " })?;
        } else if self.offset < 0 {
            out.push('-')?;
        }
        out.push_str(&control.format(format_args!("{}", self.offset.unsigned_abs()))?)?;
        Ok(())
    }
}
