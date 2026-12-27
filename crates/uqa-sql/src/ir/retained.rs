//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable evaluated constants share storage without retaining every decoded payload.

pub(crate) mod observation;
pub(crate) mod ownership;
use ownership::ConstantSource;

use std::{fmt, sync::Arc};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uqa_core::memory::{Produced, ProductionControl};
use uqa_core::{OwnedValue, Value};

use crate::{ast::ColumnType, SQLError, ScalarExpr};

/// A scalar operand borrowed from its current owner or produced with its own memory reservation.
pub enum ScalarOperand<'a> {
    Borrowed(&'a Value),
    Owned(Produced<Value>),
}

/// Planning constants use the same ownership as other read-only scalar operands.
pub use ScalarOperand as LiteralValue;

impl std::ops::Deref for ScalarOperand<'_> {
    type Target = Value;
    fn deref(&self) -> &Value {
        match self {
            Self::Borrowed(value) => value,
            Self::Owned(value) => value,
        }
    }
}

/// Read a literal without evaluating expressions. A collation wrapper retains metadata and leaves the underlying value unchanged.
pub fn literal_value_with_control<'a>(
    expression: &'a ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<Option<LiteralValue<'a>>, SQLError> {
    control.check()?;
    Ok(match expression {
        ScalarExpr::Literal(value) | ScalarExpr::TypedLiteral { value, .. } => {
            Some(LiteralValue::Borrowed(value))
        }
        ScalarExpr::RetainedLiteral(literal) => {
            crate::expr::check_statement_cancellation()?;
            Some(match literal.value.resident_value() {
                Some(value) => LiteralValue::Borrowed(value),
                None => LiteralValue::Owned(literal.value.read_with_control(control)?),
            })
        }
        ScalarExpr::Collated { expr, .. } => return literal_value_with_control(expr, control),
        _ => None,
    })
}

/// Storage for an already evaluated value. Reading must reproduce the original value without invoking SQL or changing it; implementations own their resource until the final shared handle is dropped.
pub trait ConstantValueSource: fmt::Debug + Send + Sync {
    fn read(&self, index: u64) -> Result<Value, SQLError> {
        let value = self.resident_value(index).ok_or_else(|| {
            SQLError::Internal("retained constant index is outside its owner".into())
        })?;
        Ok(ProductionControl::uncontrolled()
            .copy_value(value)?
            .into_parts()
            .0)
    }

    /// Borrow a resident immutable value when its owner exposes one. This never reads or decodes a spill record.
    fn resident_value(&self, _index: u64) -> Option<&Value> {
        None
    }

    /// External providers retain their completed output at this boundary. Built-in storage overrides this method to admit decoding before allocation.
    fn read_with_control(
        &self,
        index: u64,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>, SQLError> {
        control.check()?;
        match self.resident_value(index) {
            Some(value) => control.copy_value(value).map_err(Into::into),
            None => control
                .retain_external_value(self.read(index)?)
                .map_err(Into::into),
        }
    }

    /// Observe resident owner storage without decoding a constant or touching its spill files. External providers may have no exposed allocation observation.
    fn observe_allocations<'a>(
        &'a self,
        _observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        Ok(())
    }
}

/// An immutable positional value in a shared owner. Copying this handle never reads or copies the payload.
#[derive(Clone)]
pub struct RetainedConstantValue {
    source: Option<ConstantSource>,
    index: u64,
}

impl RetainedConstantValue {
    pub fn new(source: Arc<dyn ConstantValueSource>, index: u64) -> Self {
        Self {
            source: Some(ConstantSource::External(source)),
            index,
        }
    }

    /// Compare immutable source identity without decoding either value.
    pub fn shares_value_with(&self, other: &Self) -> bool {
        std::ptr::addr_eq(self.source(), other.source()) && self.index == other.index
    }

    fn source(&self) -> &dyn ConstantValueSource {
        self.source.as_ref().expect("live retained constant").get()
    }

    pub fn read(&self) -> Result<Value, SQLError> {
        self.read_owned().map(OwnedValue::into_inner)
    }

    fn read_owned(&self) -> Result<OwnedValue, SQLError> {
        crate::expr::check_statement_cancellation()?;
        let value = OwnedValue::new(self.source().read(self.index)?);
        crate::expr::check_statement_cancellation()?;
        Ok(value)
    }

    /// Move an evaluated value into its immutable shared owner without copying it or dropping its constructor lease.
    pub fn from_produced(
        value: Produced<Value>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::from_produced_with_footprint(value, control).map(|(value, _)| value)
    }

    fn from_produced_with_footprint(
        value: Produced<Value>,
        control: &ProductionControl<'_>,
    ) -> Result<(Self, usize), SQLError> {
        let value = value.into_owned_value().into_shared(control)?;
        let bytes = value.reserved_bytes();
        Ok((
            Self {
                source: Some(ConstantSource::Native(value)),
                index: 0,
            },
            bytes,
        ))
    }

    pub fn resident_value(&self) -> Option<&Value> {
        self.source().resident_value(self.index)
    }

    pub fn read_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>, SQLError> {
        crate::expr::check_statement_cancellation()?;
        control.check()?;
        let value = self
            .source()
            .read_with_control(self.index, control)?
            .into_owned_value();
        crate::expr::check_statement_cancellation()?;
        control.check()?;
        Ok(value.into_value())
    }

    /// Capture an evaluated payload with the capture owner's controls. An unrelated invoking SQL statement does not own catalog retention performed during mutation or rollback.
    pub(crate) fn capture_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>, SQLError> {
        control.check()?;
        let value = self
            .source()
            .read_with_control(self.index, control)?
            .into_owned_value();
        control.check()?;
        Ok(value.into_value())
    }
}

impl fmt::Debug for RetainedConstantValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetainedConstantValue")
            .field("index", &self.index)
            .finish_non_exhaustive()
    }
}

impl PartialEq for RetainedConstantValue {
    fn eq(&self, other: &Self) -> bool {
        if self.shares_value_with(other) {
            return true;
        }
        if let (Some(left), Some(right)) = (self.resident_value(), other.resident_value()) {
            return left.has_same_representation(right);
        }
        // IR representation comparison may conservatively decline a rewrite when a resource cannot be read. SQL evaluation retains the original fallible read and reports its error.
        match (self.read_owned(), other.read_owned()) {
            (Ok(left), Ok(right)) => left.has_same_representation(&right),
            _ => false,
        }
    }
}

impl Serialize for RetainedConstantValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.read_owned()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RetainedConstantValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let control = ProductionControl::uncontrolled();
        let value = control
            .finish(value, None)
            .map_err(serde::de::Error::custom)?;
        Self::from_produced(value, &control).map_err(serde::de::Error::custom)
    }
}

impl ConstantValueSource for Produced<Value> {
    fn resident_value(&self, index: u64) -> Option<&Value> {
        (index == 0).then_some(self)
    }

    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.allocation(size_of::<Self>(), size_of::<Self>())?;
        observer.child(&**self)
    }
}

impl ConstantValueSource for Produced<OwnedValue> {
    fn resident_value(&self, index: u64) -> Option<&Value> {
        (index == 0).then_some(self)
    }

    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.allocation(size_of::<Self>(), size_of::<Self>())?;
        observer.child(&***self)
    }
}

impl uqa_core::memory::ObserveAllocations for RetainedConstantValue {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        if observer.shared_owner(self.source())? {
            self.source().observe_allocations(observer)?;
        }
        Ok(())
    }
}

/// Selected result metadata shared with an already evaluated datum. Plan copies never duplicate its allocation or change its constructor lease.
#[derive(Debug, Clone, PartialEq)]
pub struct RetainedScalarLiteral(Option<Arc<Produced<RetainedLiteralData>>>);

#[derive(Debug, PartialEq)]
pub struct RetainedLiteralData {
    pub value: RetainedConstantValue,
    pub ty: Option<ColumnType>,
    pub declaration: Option<String>,
    pub collation_oid: Option<u32>,
}

impl std::ops::Deref for RetainedScalarLiteral {
    type Target = RetainedLiteralData;
    fn deref(&self) -> &Self::Target {
        self.0.as_deref().expect("live retained literal")
    }
}

impl Serialize for RetainedScalarLiteral {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.materialize()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl RetainedScalarLiteral {
    pub fn new(
        value: RetainedConstantValue,
        ty: Option<ColumnType>,
        declaration: Option<String>,
        collation_oid: Option<u32>,
    ) -> Self {
        let control = ProductionControl::uncontrolled();
        Self(Some(
            control
                .finish(
                    RetainedLiteralData {
                        value,
                        ty,
                        declaration,
                        collation_oid,
                    },
                    None,
                )
                .expect("ordinary constant metadata")
                .into_shared(&control)
                .expect("ordinary shared constant metadata"),
        ))
    }

    /// The value source retains its own storage lease. Metadata constructors supply their existing leases and this owner admits the shared header before allocation.
    pub fn with_control(
        value: RetainedConstantValue,
        ty: Option<Produced<ColumnType>>,
        declaration: Option<Produced<String>>,
        collation_oid: Option<u32>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let (ty, ty_memory) = match ty {
            Some(ty) => {
                let (ty, memory) = ty.into_parts();
                (Some(ty), memory)
            }
            None => (None, control.empty_reservation()),
        };
        let (declaration, declaration_memory) = match declaration {
            Some(name) => {
                let (name, memory) = name.into_parts();
                (Some(name), memory)
            }
            None => (None, control.empty_reservation()),
        };
        let data = RetainedLiteralData {
            value,
            ty,
            declaration,
            collation_oid,
        };
        Ok(Self(Some(
            control
                .finish(data, control.combine(ty_memory, declaration_memory))?
                .into_shared(control)?,
        )))
    }

    /// Copy an evaluated literal and its selected metadata into independent capture ownership without consulting an unrelated statement's cancellation.
    pub(crate) fn capture_with_footprint(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<(Self, usize), SQLError> {
        Ok(crate::catalog::work::inline(
            self.capture_with_footprint_from(control, &mut ()),
        )?)
    }

    pub(crate) async fn capture_with_footprint_from<W: crate::plan::ScalarInputWork>(
        &self,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> Result<(Self, usize), W::Error>
    where
        W::Error: From<crate::schema::retention::CatalogRetentionError>,
    {
        use crate::schema::retention::CatalogRetentionError;

        control.check()?;
        let value = match self.value.source.as_ref().expect("live retained constant") {
            ConstantSource::Native(value) => work.value(value, control).await?,
            ConstantSource::External(_) => self
                .value
                .capture_with_control(control)
                .map_err(CatalogRetentionError::from)?,
        }
        .into_owned_value();
        control.check()?;
        let ty = match &self.ty {
            Some(ty) => Some(work.ty(ty, control).await?),
            None => None,
        };
        let declaration = match &self.declaration {
            Some(name) => Some(work.text(name, control).await?),
            None => None,
        };
        Ok(Self::from_produced(
            value.into_value(),
            ty,
            declaration,
            self.collation_oid,
            control,
        )
        .map_err(CatalogRetentionError::from)?)
    }

    /// Construct independent retained payload and metadata owners and report their complete admitted footprint without walking or decoding the completed value.
    pub(crate) fn from_produced(
        value: Produced<Value>,
        ty: Option<Produced<ColumnType>>,
        declaration: Option<Produced<String>>,
        collation_oid: Option<u32>,
        control: &ProductionControl<'_>,
    ) -> Result<(Self, usize), SQLError> {
        let (value, value_bytes) =
            RetainedConstantValue::from_produced_with_footprint(value, control)?;
        let literal = Self::with_control(value, ty, declaration, collation_oid, control)?;
        let bytes = value_bytes
            .checked_add(
                literal
                    .0
                    .as_ref()
                    .expect("live retained literal")
                    .reserved_bytes(),
            )
            .ok_or(uqa_core::memory::MemoryError::SizeOverflow)?;
        Ok((literal, bytes))
    }

    /// Materialize one value only at an interface that requires an owned literal. Cloning plans retains the shared owner instead.
    pub fn materialize(&self) -> Result<crate::ScalarExpr, SQLError> {
        let value = self.value.read()?;
        let Some(declaration) = &self.declaration else {
            return Ok(crate::ScalarExpr::Literal(value));
        };
        Ok(crate::ScalarExpr::TypedLiteral {
            value,
            ty: declaration.clone(),
            bound_type: self.ty.clone(),
            parameter_index: None,
            composite_source: None,
            collation_oid: self.collation_oid,
        })
    }
}

impl uqa_core::memory::ObserveAllocations for RetainedScalarLiteral {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        if observer.shared_owner(self.0.as_deref().expect("live retained literal"))? {
            observer.allocation(
                size_of::<Produced<RetainedLiteralData>>(),
                size_of::<Produced<RetainedLiteralData>>(),
            )?;
            observer.child(&self.value)?;
            observer.child(&self.ty)?;
            observer.child(&self.declaration)?;
        }
        Ok(())
    }
}

/// Planner supplies a successfully evaluated constant; execution supplies its bounded storage implementation.
pub trait ConstantValueStorage: fmt::Debug + Send + Sync {
    fn retain(&self, value: Value) -> Result<RetainedConstantValue, SQLError>;

    /// Transfer an evaluated owner through the storage boundary. Native stores override this callback to admit encoding workspace and enforce cancellation inside atomic publication; the default adapts an external storage implementation.
    fn retain_produced(
        &self,
        value: Produced<Value>,
        control: &ProductionControl<'_>,
    ) -> Result<RetainedConstantValue, SQLError> {
        let value = value.into_owned_value();
        control.check()?;
        let (value, memory) = value.into_parts();
        let retained = self.retain(value.into_inner());
        drop(memory);
        retained
    }
}

#[cfg(test)]
mod tests;
