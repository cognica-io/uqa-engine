//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Strict address decoding retains each complete name and physical identity.

use super::{memory_image_namespace, MemoryImageFamily};
use crate::{
    backup::UnitAddress, read_control::StorageReadControl, StorageBackendError,
    StorageBackendResult,
};
use uqa_core::{
    memory::{Budgeted, BudgetedString, BudgetedVec, MemoryError},
    DocId,
};

/// An immutable decoded name. Clones retain the original buffer and admitted shared header without copying its bytes.
#[derive(Clone, Debug)]
pub struct MemoryImageName(std::sync::Arc<Budgeted<String>>);

impl MemoryImageName {
    pub fn from_budgeted(value: Budgeted<String>) -> Result<Self, MemoryError> {
        Ok(Self(value.into_shared()?))
    }
}

impl PartialEq for MemoryImageName {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0) || self.0.as_str() == other.0.as_str()
    }
}

impl Eq for MemoryImageName {}

impl std::ops::Deref for MemoryImageName {
    type Target = str;
    fn deref(&self) -> &str {
        self.0.as_str()
    }
}

impl AsRef<str> for MemoryImageName {
    fn as_ref(&self) -> &str {
        self
    }
}

/// A decoded memory image address. Component owners interpret catalog slots, resource kinds and metadata slots.
#[derive(Debug)]
pub enum DecodedMemoryImageAddress {
    Header,
    Catalog(u16),
    MultiXact(std::num::NonZeroU32),
    LargeObjectPage {
        oid: u32,
        page: u32,
    },
    FieldAnalyzer {
        table: MemoryImageName,
        field: MemoryImageName,
    },
    Resource {
        kind: u8,
        name: MemoryImageName,
    },
    Table {
        schema: BudgetedString,
        relation: BudgetedString,
        object: [u8; 16],
        generation: [u8; 16],
        unit: DecodedMemoryTableUnit,
    },
}

#[derive(Debug)]
pub enum DecodedMemoryTableUnit {
    Metadata(u8),
    Document(DocId),
    Text(DocId),
    Vector(MemoryImageName),
    ValueIndex {
        name: MemoryImageName,
        document: Option<DocId>,
    },
    TupleMark(uqa_core::TupleLocation),
    TupleRetirement(uqa_core::TupleLocation),
}

/// Decode exactly one address from the selected memory mapping. Names own their original UTF-8 bytes and admission, including embedded NUL. Unknown structural tags, malformed escapes, truncation, trailing bytes and another mapping's namespace/generation fail.
pub fn read_memory_image_address(
    address: UnitAddress<'_>,
    control: &StorageReadControl,
) -> StorageBackendResult<DecodedMemoryImageAddress> {
    control.check()?;
    if address.namespace != memory_image_namespace() || address.generation != 0 {
        return Err(invalid());
    }
    let mut input = Input {
        bytes: address.key,
        control,
    };
    let result = match address.family {
        family if family == MemoryImageFamily::Header as u16 => DecodedMemoryImageAddress::Header,
        family if family == MemoryImageFamily::Catalog as u16 => {
            DecodedMemoryImageAddress::Catalog(u16::from_be_bytes(input.array()?))
        }
        family if family == MemoryImageFamily::MultiXact as u16 => {
            DecodedMemoryImageAddress::MultiXact(
                std::num::NonZeroU32::new(u32::from_be_bytes(input.array()?))
                    .ok_or_else(invalid)?,
            )
        }
        family if family == MemoryImageFamily::LargeObjectPage as u16 => {
            let oid = u32::from_be_bytes(input.array()?);
            let page = u32::from_be_bytes(input.array()?);
            if oid == 0 || page > i32::MAX as u32 {
                return Err(invalid());
            }
            DecodedMemoryImageAddress::LargeObjectPage { oid, page }
        }
        family if family == MemoryImageFamily::FieldAnalyzer as u16 => {
            DecodedMemoryImageAddress::FieldAnalyzer {
                table: input.name()?,
                field: input.name()?,
            }
        }
        family if family == MemoryImageFamily::Resource as u16 => {
            DecodedMemoryImageAddress::Resource {
                kind: input.byte()?,
                name: input.name()?,
            }
        }
        family if family == MemoryImageFamily::Table as u16 => DecodedMemoryImageAddress::Table {
            schema: input.text()?,
            relation: input.text()?,
            object: input.array()?,
            generation: input.array()?,
            unit: input.table_unit()?,
        },
        _ => return Err(invalid()),
    };
    control.check()?;
    if !input.bytes.is_empty() {
        return Err(invalid());
    }
    Ok(result)
}

struct Input<'a> {
    bytes: &'a [u8],
    control: &'a StorageReadControl,
}

impl Input<'_> {
    fn array<const N: usize>(&mut self) -> StorageBackendResult<[u8; N]> {
        let (value, remaining) = self.bytes.split_at_checked(N).ok_or_else(invalid)?;
        self.bytes = remaining;
        Ok(value.try_into().expect("fixed address field"))
    }

    fn byte(&mut self) -> StorageBackendResult<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn text(&mut self) -> StorageBackendResult<BudgetedString> {
        let mut bytes = BudgetedVec::new(self.control.memory());
        loop {
            self.control.check()?;
            let window = &self.bytes[..self.bytes.len().min(256)];
            let count = window
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(window.len());
            bytes.extend_from_slice(&window[..count])?;
            self.bytes = &self.bytes[count..];
            if count == window.len() && count != 0 {
                continue;
            }
            if self.byte()? != 0 {
                return Err(invalid());
            }
            match self.byte()? {
                0 => break,
                255 => bytes.push(0)?,
                _ => return Err(invalid()),
            }
        }
        self.control.check()?;
        let (bytes, memory) = bytes.into_parts();
        let text = String::from_utf8(bytes).map_err(|_| invalid())?;
        Ok(BudgetedString::from_budgeted(Budgeted::new(text, memory)))
    }

    fn table_unit(&mut self) -> StorageBackendResult<DecodedMemoryTableUnit> {
        use super::table_tag;
        Ok(match self.byte()? {
            table_tag::METADATA => DecodedMemoryTableUnit::Metadata(self.byte()?),
            table_tag::DOCUMENT => {
                DecodedMemoryTableUnit::Document(u64::from_be_bytes(self.array()?))
            }
            table_tag::TEXT => DecodedMemoryTableUnit::Text(u64::from_be_bytes(self.array()?)),
            table_tag::VECTOR => DecodedMemoryTableUnit::Vector(self.name()?),
            table_tag::VALUE_INDEX => {
                let name = self.name()?;
                let document = match self.byte()? {
                    0 => None,
                    1 => Some(u64::from_be_bytes(self.array()?)),
                    _ => return Err(invalid()),
                };
                DecodedMemoryTableUnit::ValueIndex { name, document }
            }
            tag @ (table_tag::TUPLE_MARK | table_tag::TUPLE_RETIREMENT) => {
                let block = u32::from_be_bytes(self.array()?);
                let offset = u16::from_be_bytes(self.array()?);
                let location = uqa_core::TupleLocation::new(block, offset).ok_or_else(invalid)?;
                if tag == table_tag::TUPLE_MARK {
                    DecodedMemoryTableUnit::TupleMark(location)
                } else {
                    DecodedMemoryTableUnit::TupleRetirement(location)
                }
            }
            _ => return Err(invalid()),
        })
    }

    fn name(&mut self) -> StorageBackendResult<MemoryImageName> {
        let (value, memory) = self.text()?.into_parts();
        Ok(MemoryImageName::from_budgeted(Budgeted::new(
            value, memory,
        ))?)
    }
}

fn invalid() -> StorageBackendError {
    StorageBackendError::Other("invalid memory image address".into())
}

#[cfg(test)]
mod tests;
