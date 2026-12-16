//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed-size fields shared by stored catalog records and the streaming image.
//! Optional functions use the vacant, all-zero identity. A partially vacant
//! identity is invalid, even for an optional function.

use super::{
    BaseTypeHooks, BaseTypeIO, BaseTypeLayout, BaseTypeMetadata, TypeAlignment, TypeProcedure,
    TypeStorage,
};
use serde::{Deserialize, Serialize};

type ProcedureBytes = [u8; size_of::<u32>() + size_of::<[u8; 16]>()];

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TypeFields {
    pub attributes: [u8; 8],
    pub oids: [u32; 7],
    pub input: ProcedureBytes,
    pub output: ProcedureBytes,
    pub receive: ProcedureBytes,
    pub send: ProcedureBytes,
}

fn encode(proc: TypeProcedure) -> ProcedureBytes {
    let mut bytes = ProcedureBytes::default();
    let (oid, id) = bytes.split_at_mut(size_of::<u32>());
    oid.copy_from_slice(&proc.oid.to_le_bytes());
    id.copy_from_slice(&proc.object_id);
    bytes
}

fn decode(bytes: ProcedureBytes) -> TypeProcedure {
    let (oid, id) = bytes.split_at(size_of::<u32>());
    let oid = u32::from_le_bytes(oid.try_into().expect("procedure OID"));
    let object_id = id.try_into().expect("procedure identity");
    TypeProcedure { oid, object_id }
}

fn optional(bytes: ProcedureBytes) -> Option<TypeProcedure> {
    (bytes != ProcedureBytes::default()).then(|| decode(bytes))
}

impl From<BaseTypeMetadata> for TypeFields {
    fn from(value: BaseTypeMetadata) -> Self {
        let BaseTypeMetadata {
            array_oid,
            hooks,
            io,
            layout,
            collation_oid,
            category,
            preferred,
            delimiter,
        } = value;
        let BaseTypeHooks {
            modifier_input,
            modifier_output,
            analyze,
            subscript,
            element,
        } = hooks;
        let BaseTypeLayout {
            length,
            by_value,
            alignment,
            storage,
        } = layout;
        let [low, high] = length.to_le_bytes();
        Self {
            attributes: [
                low,
                high,
                u8::from(by_value),
                alignment.catalog_name().as_bytes()[0],
                storage.catalog_name().as_bytes()[0],
                category,
                u8::from(preferred),
                delimiter,
            ],
            oids: [
                array_oid,
                collation_oid,
                modifier_input,
                modifier_output,
                analyze,
                subscript,
                element,
            ],
            input: encode(io.input),
            output: encode(io.output),
            receive: io.receive.map(encode).unwrap_or_default(),
            send: io.send.map(encode).unwrap_or_default(),
        }
    }
}

impl TryFrom<TypeFields> for BaseTypeMetadata {
    type Error = &'static str;

    fn try_from(fields: TypeFields) -> Result<Self, Self::Error> {
        let [low, high, by_value, alignment, storage, category, preferred, delimiter] =
            fields.attributes;
        let [array_oid, collation_oid, modifier_input, modifier_output, analyze, subscript, element] =
            fields.oids;
        if by_value > 1 || preferred > 1 {
            return Err("invalid base type attributes");
        }
        let layout = BaseTypeLayout {
            length: i16::from_le_bytes([low, high]),
            by_value: by_value != 0,
            alignment: TypeAlignment::from_catalog(alignment).ok_or("invalid alignment")?,
            storage: TypeStorage::from_catalog(storage).ok_or("invalid storage")?,
        };
        let io = BaseTypeIO {
            input: decode(fields.input),
            output: decode(fields.output),
            receive: optional(fields.receive),
            send: optional(fields.send),
        };
        let hooks = BaseTypeHooks {
            modifier_input,
            modifier_output,
            analyze,
            subscript,
            element,
        };
        let metadata = Self {
            array_oid,
            hooks,
            io,
            layout,
            collation_oid,
            category,
            preferred: preferred != 0,
            delimiter,
        };
        metadata.validate()?;
        Ok(metadata)
    }
}
