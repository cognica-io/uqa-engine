//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Heap tuple headers and fields use the shared admitted SQL Datum codec.

use super::super::Descriptors;
use super::{align, pg_type_align, pg_type_len, pg_type_storage, CompositeTypeDescriptor, Value};
use crate::{
    expr::{
        composites::{CompositeTypeCatalog, TupleType},
        datums::encoding::{append, encode as encode_value, header, invalid, pad_to},
    },
    SQLError,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

mod arrays;
pub(crate) use arrays::{
    payload as array_payload, payload_with_control as array_payload_with_control,
};

pub(super) struct EncodedTuple {
    pub bytes: Produced<Vec<u8>>,
    pub positions: Produced<Vec<Option<usize>>>,
    pub start: usize,
    pub header: FormedTupleHeader,
}

/// A materialized heap Datum still has a composite header when write policies inspect it.
#[derive(Clone, Copy)]
pub struct FormedTupleHeader {
    length_word: u32,
    type_modifier: i32,
    type_oid: u32,
}

impl FormedTupleHeader {
    /// Converting a minimal tuple to a heap tuple clears the transaction words.
    pub const fn from_minimal_tuple() -> Self {
        Self {
            length_word: 0,
            type_modifier: 0,
            type_oid: 0,
        }
    }

    fn write(self, mut bytes: &mut [u8]) {
        let length = self.length_word.to_le_bytes();
        let modifier = self.type_modifier.to_le_bytes();
        let descriptor = self.type_oid.to_le_bytes();
        let location = uqa_core::TupleIdentifier::INVALID.to_le_bytes();
        for field in [length.as_slice(), &modifier, &descriptor, &location] {
            let (slot, remaining) = bytes.split_at_mut(field.len());
            slot.copy_from_slice(field);
            bytes = remaining;
        }
    }

    /// Read a system attribute from the heap slot before the table assigns its transaction header.
    pub fn attribute(self, attribute: crate::schema::columns::SystemAttribute) -> Option<Value> {
        use crate::schema::columns::SystemAttribute;
        Some(match attribute {
            SystemAttribute::TupleLocation => {
                Value::TupleIdentifier(uqa_core::TupleIdentifier::INVALID)
            }
            SystemAttribute::InsertingTransaction => Value::Int(i64::from(self.length_word)),
            SystemAttribute::DeletingTransaction => {
                Value::Int(i64::from(self.type_modifier.cast_unsigned()))
            }
            SystemAttribute::InsertingCommand | SystemAttribute::DeletingCommand => {
                Value::Int(i64::from(self.type_oid))
            }
            SystemAttribute::TableOID => return None,
        })
    }
}

pub(super) fn encode(
    fields: &uqa_core::RecordValue,
    descriptor: &CompositeTypeDescriptor,
    descriptors: &Descriptors,
) -> Option<(Vec<u8>, Vec<Option<usize>>, usize)> {
    let output = encode_with_control(
        fields,
        descriptor,
        Some(descriptors),
        &ProductionControl::uncontrolled(),
    )
    .ok()?;
    Some((
        output
            .bytes
            .into_uncontrolled()
            .expect("ordinary tuple encoding"),
        output
            .positions
            .into_uncontrolled()
            .expect("ordinary tuple positions"),
        output.start,
    ))
}

pub(super) fn encode_with_control(
    fields: &uqa_core::RecordValue,
    descriptor: &CompositeTypeDescriptor,
    catalog: Option<&dyn CompositeTypeCatalog>,
    control: &ProductionControl<'_>,
) -> Result<EncodedTuple, SQLError> {
    let has_null = fields.iter().any(|(_, value)| matches!(value, Value::Null));
    encode_fields(
        descriptor,
        TupleType::unmodified(descriptor.type_oid),
        has_null,
        catalog,
        control,
        |name| {
            fields
                .iter()
                .find(|(key, _)| key.as_str() == name)
                .map(|(_, value)| value)
                .ok_or_else(invalid)
        },
    )
}

/// Form the same heap header from a physical row descriptor and its field values. The slot supplies its own row type.
pub fn form_tuple_header_with_control<'v>(
    descriptor: &CompositeTypeDescriptor,
    slot_type: TupleType,
    catalog: Option<&dyn CompositeTypeCatalog>,
    control: &ProductionControl<'_>,
    field: impl Fn(&str) -> Option<&'v Value>,
) -> Result<FormedTupleHeader, SQLError> {
    let value = |name: &str| field(name).unwrap_or(&Value::Null);
    let has_null = descriptor
        .attributes
        .iter()
        .any(|attribute| matches!(value(&attribute.name), Value::Null));
    Ok(
        encode_fields(descriptor, slot_type, has_null, catalog, control, |name| {
            Ok(value(name))
        })?
        .header,
    )
}

fn encode_fields<'v>(
    descriptor: &CompositeTypeDescriptor,
    slot_type: TupleType,
    has_null: bool,
    catalog: Option<&dyn CompositeTypeCatalog>,
    control: &ProductionControl<'_>,
    field: impl Fn(&str) -> Result<&'v Value, SQLError>,
) -> Result<EncodedTuple, SQLError> {
    control.check()?;
    let count = usize::try_from(descriptor.physical_width()).map_err(|_| invalid())?;
    let has_null = has_null || !descriptor.dropped.is_empty();
    let start =
        align(23 + if has_null { count.div_ceil(8) } else { 0 }, b'd').ok_or_else(invalid)?;
    let mut bytes = ProductionVec::new(*control);
    pad_to(&mut bytes, start)?;
    bytes.as_mut_slice()[18..20]
        .copy_from_slice(&u16::try_from(count).map_err(|_| invalid())?.to_le_bytes());
    bytes.as_mut_slice()[22] = u8::try_from(start).map_err(|_| invalid())?;
    let mut mask = u16::from(has_null);
    let mut positions = ProductionVec::new(*control);
    positions.reserve(descriptor.attributes.len())?;
    for attribute in &descriptor.attributes {
        control.check()?;
        let value = field(&attribute.name)?;
        if matches!(value, Value::Null) {
            positions.push_copy(None)?;
            continue;
        }
        if has_null {
            let bit = usize::try_from(attribute.number - 1).map_err(|_| invalid())?;
            *bytes
                .as_mut_slice()
                .get_mut(23 + bit / 8)
                .ok_or_else(invalid)? |= 1 << (bit % 8);
        }
        let length = pg_type_len(&attribute.ty);
        let payload = encode_value(value, &attribute.ty, catalog, control)?;
        if length == -1 {
            mask |= 2;
            let short = payload.len() < 127 && pg_type_storage(&attribute.ty) != "p";
            if !short {
                let aligned = align(bytes.len(), pg_type_align(&attribute.ty).as_bytes()[0])
                    .ok_or_else(invalid)?;
                pad_to(&mut bytes, aligned)?;
            }
            positions.push_copy(Some(bytes.len()))?;
            if short {
                bytes.push_copy(((payload.len() as u8 + 1) << 1) | 1)?;
            } else {
                append(&mut bytes, &header(payload.len())?)?;
            }
        } else {
            if payload.len() != usize::try_from(length).map_err(|_| invalid())? {
                return Err(invalid());
            }
            let aligned = align(bytes.len(), pg_type_align(&attribute.ty).as_bytes()[0])
                .ok_or_else(invalid)?;
            pad_to(&mut bytes, aligned)?;
            positions.push_copy(Some(bytes.len()))?;
        }
        append(&mut bytes, &payload)?;
    }
    bytes.as_mut_slice()[20..22].copy_from_slice(&mask.to_le_bytes());
    let total = header(bytes.len().checked_sub(4).ok_or_else(invalid)?)?;
    let header = FormedTupleHeader {
        length_word: u32::from_le_bytes(total),
        type_modifier: slot_type.modifier,
        type_oid: slot_type.oid,
    };
    header.write(bytes.as_mut_slice());
    Ok(EncodedTuple {
        header,
        bytes: bytes.finish()?,
        positions: positions.finish()?,
        start,
    })
}
