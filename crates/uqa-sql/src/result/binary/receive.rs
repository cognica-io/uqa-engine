//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Binary field input follows the selected catalog type. Container OIDs
//! supplied by a client never choose the receive procedure.

use super::{traversal::Frames, ColumnType, Produced, ProductionControl, SQLError, Value};
use crate::{
    catalog::{oids::FIRST_GENBKI_OBJECT_ID, type_metadata::pg_type_oid},
    expr::{
        composites::{constructor, descriptor_with_control, OwnedCompositeTypeDescriptor},
        EngineHook,
    },
};
use uqa_core::ArrayValue;

mod scalar;

type Result<T> = std::result::Result<T, SQLError>;

/// Read one field from Bind or COPY, including domain checks for NULL.
pub fn read_postgres_binary_with_control(
    data: Option<&[u8]>,
    ty: &ColumnType,
    engine: &dyn EngineHook,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let reader = Reader {
        engine,
        control: *control,
    };
    let mut parents = Frames::<Group<'_>>::new(control);
    let mut current = reader.start(data, ty)?;
    loop {
        control.check()?;
        let value = match current {
            Step::Next(mut group) => {
                if let Some(next) = group.child(&reader)? {
                    parents.push(group)?;
                    current = next;
                    continue;
                }
                group.finish(&reader)?
            }
            Step::Ready(value) => value,
        };
        let Some(mut parent) = parents.pop() else {
            return reader.domain(value, ty);
        };
        let index = parent.fields.items().len();
        let child = parent
            .kind
            .at(index)
            .ok_or_else(|| invalid("unexpected field"))?;
        parent.fields.push(reader.domain(value, child)?)?;
        current = Step::Next(parent);
    }
}

struct Reader<'e, 'c> {
    engine: &'e dyn EngineHook,
    control: ProductionControl<'c>,
}

enum Step<'a> {
    Ready(Produced<Value>),
    Next(Group<'a>),
}

struct Group<'a> {
    kind: Kind,
    cursor: Cursor<'a>,
    fields: Frames<Produced<Value>>,
}

enum Kind {
    Array {
        element: Produced<ColumnType>,
        shape: Shape,
    },
    Record(OwnedCompositeTypeDescriptor),
}

struct Shape {
    rank: usize,
    dimensions: [usize; ArrayValue::MAX_DIMENSIONS],
    lower: [i32; ArrayValue::MAX_DIMENSIONS],
    count: usize,
}

/// Resolve input availability before consuming a COPY stream.
pub fn select_postgres_binary_input(
    ty: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<()> {
    control.check()?;
    base(ty, control).map(|_| ())
}

fn base<'a>(mut ty: &'a ColumnType, control: &ProductionControl<'_>) -> Result<&'a ColumnType> {
    while let ColumnType::Domain { base, .. } = ty {
        control.check()?;
        ty = base;
    }
    if let ColumnType::Base(reference) = ty {
        reference.receive_procedure()?;
    }
    Ok(ty)
}

impl Reader<'_, '_> {
    fn domain(&self, value: Produced<Value>, ty: &ColumnType) -> Result<Produced<Value>> {
        if let ColumnType::Domain { .. } = ty {
            if let Some(result) =
                self.engine
                    .cast_domain_with_control(&value, None, ty, &self.control)?
            {
                return Ok(result);
            }
        }
        Ok(value)
    }

    fn start<'a>(&self, data: Option<&'a [u8]>, declared: &ColumnType) -> Result<Step<'a>> {
        self.control.check()?;
        let ty = base(declared, &self.control)?;
        let Some(bytes) = data else {
            return Ok(Step::Ready(
                self.control
                    .finish(Value::Null, self.control.empty_reservation())?,
            ));
        };
        let mut cursor = Cursor(bytes);
        let kind = match ty {
            ColumnType::Array(element) => {
                let mut element = element.as_ref();
                while let ColumnType::Array(inner) = element {
                    self.control.check()?;
                    element = inner;
                }
                let shape = cursor.shape(element)?;
                base(element, &self.control)?;
                Kind::Array {
                    element: element.clone_with_control(&self.control)?,
                    shape,
                }
            }
            ColumnType::Composite(reference) => {
                let descriptor = descriptor_with_control(
                    self.engine.composite_types(),
                    reference.oid,
                    &self.control,
                )?;
                if cursor.length()? != descriptor.attributes.len() {
                    return Err(invalid("wrong number of columns in binary data"));
                }
                Kind::Record(descriptor)
            }
            _ => {
                let value = self.scalar(bytes, ty)?;
                return Ok(Step::Ready(value));
            }
        };
        Ok(Step::Next(Group {
            kind,
            cursor,
            fields: Frames::new(&self.control),
        }))
    }
}

impl Kind {
    fn at(&self, index: usize) -> Option<&ColumnType> {
        match self {
            Self::Array { element, shape } => (index < shape.count).then_some(element),
            Self::Record(record) => record.attributes.get(index).map(|attribute| &attribute.ty),
        }
    }
}

impl<'a> Group<'a> {
    fn child(&mut self, reader: &Reader<'_, '_>) -> Result<Option<Step<'a>>> {
        let index = self.fields.items().len();
        let Some(ty) = self.kind.at(index) else {
            return Ok(None);
        };
        if matches!(self.kind, Kind::Record(_)) {
            self.cursor.check_oid(ty)?;
        }
        reader.start(self.cursor.field()?, ty).map(Some)
    }

    fn finish(mut self, reader: &Reader<'_, '_>) -> Result<Produced<Value>> {
        if !self.cursor.0.is_empty() {
            return Err(invalid("trailing bytes after binary value"));
        }
        let control = &reader.control;
        self.fields.items().reverse();
        let take = |_| {
            self.fields
                .pop()
                .ok_or_else(|| invalid("missing binary field"))
        };
        let value = match self.kind {
            Kind::Record(descriptor) => constructor::construct_current_with_control(
                &descriptor,
                reader.engine.composite_types(),
                control,
                take,
            )?,
            Kind::Array { element, shape } => {
                let array = ArrayValue::from_row_major_with_control(
                    &shape.dimensions[..shape.rank],
                    &shape.lower[..shape.rank],
                    shape.count,
                    control,
                    take,
                )?
                .ok_or_else(|| invalid("invalid array dimensions"))?;
                let (array, memory) = array.into_parts();
                let oid = pg_type_oid(&element) as u32;
                control.finish(Value::Array(array.with_element_type_oid(Some(oid))), memory)?
            }
        };
        Ok(value)
    }
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (field, rest) = self.0.split_at_checked(n).ok_or_else(short)?;
        self.0 = rest;
        Ok(field)
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(
            self.take(4)?.try_into().map_err(|_| short())?,
        ))
    }

    fn length(&mut self) -> Result<usize> {
        usize::try_from(self.i32()?).map_err(|_| invalid("invalid binary length"))
    }

    fn field(&mut self) -> Result<Option<&'a [u8]>> {
        match self.i32()? {
            -1 => Ok(None),
            n => self
                .take(usize::try_from(n).map_err(|_| invalid("invalid binary field length"))?)
                .map(Some),
        }
    }

    fn check_oid(&mut self, ty: &ColumnType) -> Result<()> {
        let supplied = u32::from_be_bytes(self.take(4)?.try_into().map_err(|_| short())?);
        let expected = pg_type_oid(ty) as u32;
        if expected != supplied && expected.max(supplied) < FIRST_GENBKI_OBJECT_ID {
            return Err(SQLError::Routine {
                sqlstate: "42804".into(),
                message: format!("binary data has type {supplied} instead of expected {expected}"),
            });
        }
        Ok(())
    }

    fn shape(&mut self, element: &ColumnType) -> Result<Shape> {
        let rank = self.length()?;
        if rank > ArrayValue::MAX_DIMENSIONS {
            return Err(SQLError::Routine {
                sqlstate: "54000".into(),
                message: format!(
                    "number of array dimensions ({rank}) exceeds the maximum allowed ({})",
                    ArrayValue::MAX_DIMENSIONS
                ),
            });
        }
        if !matches!(self.i32()?, 0 | 1) {
            return Err(invalid("invalid array flags"));
        }
        self.check_oid(element)?;
        let mut shape = Shape {
            rank,
            dimensions: [0; ArrayValue::MAX_DIMENSIONS],
            lower: [0; ArrayValue::MAX_DIMENSIONS],
            count: usize::from(rank != 0),
        };
        for index in 0..rank {
            let length = self.i32()?;
            let lower = self.i32()?;
            let size = usize::try_from(length).map_err(|_| invalid("invalid array dimensions"))?;
            lower.checked_add(length).ok_or_else(super::size_error)?;
            shape.dimensions[index] = size;
            shape.lower[index] = lower;
            shape.count = shape
                .count
                .checked_mul(size)
                .ok_or_else(super::size_error)?;
        }
        Ok(shape)
    }
}

pub(super) fn invalid(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "22P03".into(),
        message: message.into(),
    }
}

pub(super) fn short() -> SQLError {
    SQLError::Routine {
        sqlstate: "08P01".into(),
        message: "insufficient data left in message".into(),
    }
}
