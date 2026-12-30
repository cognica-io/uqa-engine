//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Builtin scalar conversion kernels selected from resolved SQL identities.

use super::{numeric::NumericCast, Produced, ProductionControl, Result, SQLError, Value};
use crate::{expr::EngineHook, ColumnType};

mod temporal;
use temporal::TemporalCast;

/// A conversion's immutable selection, without retaining a row value or a catalog decision.
#[derive(Clone, Debug)]
pub struct ResolvedCast {
    source: Source,
    target: Target,
}

#[derive(Clone, Copy, Debug)]
enum Source {
    Numeric,
    Real,
    InternalChar,
    Inet,
    Point,
    Statistics(crate::ast::StatisticsKind),
    Scalar,
    Temporal,
}

#[derive(Clone, Copy, Debug)]
enum Target {
    Numeric(NumericCast),
    Text,
    Varchar(Option<u32>),
    Character(u32),
    Bpchar,
    Boolean,
    Uuid,
    Inet,
    Point,
    JSONPath,
    JSON { binary: bool },
    Temporal(TemporalCast),
}

impl Target {
    fn column_type(self) -> ColumnType {
        match self {
            Self::Numeric(numeric) => numeric.target_type(),
            Self::Text => ColumnType::Text,
            Self::Varchar(length) => ColumnType::Varchar(length),
            Self::Character(length) => ColumnType::Character(length),
            Self::Bpchar => ColumnType::Bpchar,
            Self::Boolean => ColumnType::Boolean,
            Self::Uuid => ColumnType::Uuid,
            Self::Inet => ColumnType::Inet,
            Self::Point => ColumnType::Point,
            Self::JSONPath => ColumnType::JSONPath,
            Self::JSON { binary: false } => ColumnType::JSON,
            Self::JSON { binary: true } => ColumnType::JSONB,
            Self::Temporal(cast) => cast.column_type(),
        }
    }
}

impl ResolvedCast {
    /// Select builtin scalar kernels whose identities do not depend on a live catalog or session setting. Temporal conversions still consult live settings on every row.
    pub fn select(source: &ColumnType, target: &ColumnType) -> Option<Self> {
        let source_type = source;
        let source = scalar_source(source_type)?;
        let target = match target {
            ColumnType::Text => Target::Text,
            ColumnType::Varchar(length) => Target::Varchar(*length),
            ColumnType::Character(length) => Target::Character(*length),
            ColumnType::Bpchar => Target::Bpchar,
            ColumnType::Boolean => Target::Boolean,
            ColumnType::Uuid => Target::Uuid,
            ColumnType::Inet => Target::Inet,
            ColumnType::Point => Target::Point,
            ColumnType::JSONPath => Target::JSONPath,
            ColumnType::JSON => Target::JSON { binary: false },
            ColumnType::JSONB => Target::JSON { binary: true },
            _ => match TemporalCast::select(target) {
                Some(cast) => Target::Temporal(cast),
                None if !matches!(source, Source::Temporal) => Target::Numeric(
                    NumericCast::select(source_type, target)
                        .or_else(|| NumericCast::select(target, target))?,
                ),
                None => return None,
            },
        };
        if matches!(source, Source::Temporal)
            && !matches!(
                target,
                Target::Temporal(_)
                    | Target::Text
                    | Target::Varchar(_)
                    | Target::Character(_)
                    | Target::Bpchar
            )
        {
            return None;
        }
        Some(Self { source, target })
    }

    /// The narrower numeric selection exposed by the existing numeric cast API.
    pub fn numeric(&self) -> Option<NumericCast> {
        match (self.source, self.target) {
            (Source::Numeric | Source::Real, Target::Numeric(numeric)) => Some(numeric),
            _ => None,
        }
    }

    /// Catalog-bearing carriers keep their existing physical output and live label paths even when a caller supplies a builtin source schema.
    pub(crate) fn accepts(&self, value: &Value) -> bool {
        matches!(
            value,
            Value::Null
                | Value::Int(_)
                | Value::Float(_)
                | Value::Decimal(_)
                | Value::Bool(_)
                | Value::Str(_)
                | Value::FixedChar(_)
                | Value::Bytes(_)
                | Value::Json(_)
                | Value::JsonB(_)
        ) || (self.numeric().is_some() && matches!(value, Value::Datum(_)))
            || (matches!(self.source, Source::Temporal) && matches!(value, Value::Temporal(_)))
    }

    /// Reuse only type selection. The original source and target spellings must identify this selection; borrowing them preserves fallback callback/error order without constructing another name. Current callbacks, cancellation, values and allocation admission remain part of each evaluation.
    pub fn evaluate_with_catalog(
        &self,
        value: &Value,
        source_name: &str,
        target_name: &str,
        engine: Option<&dyn EngineHook>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        control.check()?;
        if !self.accepts(value) {
            return super::super::cast_value_with_type_resolution_with_control(
                value,
                Some(source_name),
                target_name,
                engine,
                control,
            );
        }
        super::super::context::evaluate_selected_cast(self, value, source_name, engine, control)
    }

    pub(crate) fn target_type(&self) -> ColumnType {
        self.target.column_type()
    }

    /// Run after the ordinary catalog checks, using the same scalar value constructors as named casts.
    #[cfg(test)]
    pub(crate) fn evaluate(
        &self,
        value: &Value,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        self.evaluate_from(value, None, control)
    }

    pub(crate) fn evaluate_from(
        &self,
        value: &Value,
        source_name: Option<&str>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        control.check()?;
        if let Target::Numeric(numeric) = self.target {
            if matches!(self.source, Source::InternalChar)
                && matches!(numeric, NumericCast::Integer)
                && !matches!(value, Value::Null)
            {
                return Ok(control.finish(
                    super::binary_oid::cast_integer_from(value, Some("\"char\""), control)?,
                    control.empty_reservation(),
                )?);
            }
            return numeric.evaluate(value, control);
        }
        if matches!(value, Value::Null) {
            return Ok(control.finish(Value::Null, control.empty_reservation())?);
        }
        match self.target {
            Target::Text | Target::Varchar(_) | Target::Bpchar | Target::Character(_) => {
                self.text(value, control)
            }
            Target::Boolean => {
                Ok(control.finish(super::cast_boolean(value)?, control.empty_reservation())?)
            }
            Target::Uuid => super::cast_uuid(value, control),
            Target::Inet => super::inet::cast(value, control),
            Target::Point => super::point::cast(value, control),
            Target::JSONPath => super::super::json::cast_path(value, control),
            Target::JSON { binary } => {
                super::super::json::cast_json_value_with_control(value, binary, control)
            }
            Target::Temporal(cast) => cast.evaluate(value, source_name, control),
            Target::Numeric(_) => unreachable!("numeric conversion already executed"),
        }
    }

    fn text(&self, value: &Value, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
        let source = match self.source {
            Source::Real => Some(ColumnType::Real),
            Source::InternalChar => Some(ColumnType::InternalChar),
            Source::Inet => Some(ColumnType::Inet),
            Source::Point => Some(ColumnType::Point),
            Source::Statistics(kind) => Some(ColumnType::Statistics(kind)),
            Source::Numeric | Source::Scalar | Source::Temporal => None,
        };
        let text = match (self.target, value) {
            (Target::Bpchar, Value::FixedChar(text)) => control.copy_text(text)?,
            _ => super::cast_text_from_type(value, source.as_ref(), control)?,
        };
        let (fixed, length) = match self.target {
            Target::Bpchar => (true, None),
            Target::Character(length) => (true, Some(length)),
            Target::Varchar(length) => (false, length),
            _ => (false, None),
        };
        match length {
            Some(0) if fixed => Err(SQLError::TypeMismatch(
                "CHARACTER length must be greater than zero".into(),
            )),
            Some(length) => super::character_value(text, length as usize, fixed, control),
            None => super::text_value(text, fixed, control),
        }
    }
}

fn scalar_source(source: &ColumnType) -> Option<Source> {
    Some(match source {
        ColumnType::SmallInteger
        | ColumnType::Integer
        | ColumnType::BigInteger
        | ColumnType::DoublePrecision
        | ColumnType::Numeric { .. } => Source::Numeric,
        ColumnType::Real => Source::Real,
        ColumnType::InternalChar => Source::InternalChar,
        ColumnType::Boolean
        | ColumnType::Text
        | ColumnType::Name
        | ColumnType::Varchar(_)
        | ColumnType::Bpchar
        | ColumnType::Character(_)
        | ColumnType::Uuid
        | ColumnType::JSON
        | ColumnType::JSONB
        | ColumnType::JSONPath
        | ColumnType::Bytea => Source::Scalar,
        ColumnType::Point => Source::Point,
        ColumnType::Inet => Source::Inet,
        ColumnType::Statistics(kind) => Source::Statistics(*kind),
        temporal if TemporalCast::select(temporal).is_some() => Source::Temporal,
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
