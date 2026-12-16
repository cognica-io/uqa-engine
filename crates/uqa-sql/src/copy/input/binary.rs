//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Binary COPY framing. The selected field codecs are shared with Bind.

use super::{Input, Read, SQLError};
use crate::{
    expr::EngineHook,
    result::{read_postgres_binary_with_control, select_postgres_binary_input},
    ColumnType,
};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};

pub struct BinaryCopyDecoder<'a, 'c, R> {
    input: Input<'c, R>,
    types: &'a [ColumnType],
    engine: &'a dyn EngineHook,
}

pub struct BinaryCopyRecord {
    pub fields: Produced<Vec<Value>>,
    pub encoded_bytes: usize,
}

impl<'a, 'c, R: Read> BinaryCopyDecoder<'a, 'c, R> {
    pub fn new(
        reader: R,
        types: &'a [ColumnType],
        engine: &'a dyn EngineHook,
        control: ProductionControl<'c>,
    ) -> Result<Self, SQLError> {
        for ty in types {
            select_postgres_binary_input(ty, &control)?;
        }
        let mut input = Input::new(reader, control);
        if input.fixed()? != crate::copy::BINARY_SIGNATURE {
            return Err(malformed("COPY file signature not recognized"));
        }
        let flags = u32::from_be_bytes(input.fixed()?);
        if flags >> u16::BITS != 0 {
            return Err(malformed("unrecognized critical flags in COPY file header"));
        }
        let extra = usize::try_from(i32::from_be_bytes(input.fixed()?))
            .map_err(|_| malformed("invalid COPY header extension length"))?;
        input.chunks(extra, |_| Ok(()))?;
        Ok(Self {
            input,
            types,
            engine,
        })
    }

    pub fn read_record(&mut self) -> Result<Option<BinaryCopyRecord>, SQLError> {
        self.input.check()?;
        if self.input.peek()?.is_none() {
            return Ok(None);
        }
        let columns = i16::from_be_bytes(self.input.fixed()?);
        if columns == -1 {
            if self.input.peek()?.is_some() {
                return Err(malformed("received copy data after EOF marker"));
            }
            return Ok(None);
        }
        if usize::try_from(columns).ok() != Some(self.types.len()) {
            return Err(malformed(format!(
                "row field count is {columns}, expected {}",
                self.types.len()
            )));
        }
        let control = self.input.control;
        let mut fields = ProductionVec::new(control);
        let mut encoded_bytes = size_of::<i16>();
        for ty in self.types {
            let length = i32::from_be_bytes(self.input.fixed()?);
            let data = if length == -1 {
                None
            } else {
                let length =
                    usize::try_from(length).map_err(|_| malformed("invalid field size"))?;
                let mut field = ProductionVec::new(control);
                self.input
                    .chunks(length, |part| Ok(field.extend_from_slice(part)?))?;
                Some(field.finish()?)
            };
            let bytes = data.as_deref().map(Vec::as_slice);
            encoded_bytes = encoded_bytes
                .checked_add(size_of::<i32>() + bytes.map_or(0, <[u8]>::len))
                .ok_or_else(|| malformed("row is too large"))?;
            fields.push_produced(read_postgres_binary_with_control(
                bytes,
                ty,
                self.engine,
                &control,
            )?)?;
        }
        Ok(Some(BinaryCopyRecord {
            fields: fields.finish()?,
            encoded_bytes,
        }))
    }
}

impl<R: Read> Input<'_, R> {
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], SQLError> {
        let mut field = [0_u8; N];
        let mut offset = 0;
        self.chunks(N, |part| {
            field[offset..offset + part.len()].copy_from_slice(part);
            offset += part.len();
            Ok(())
        })?;
        Ok(field)
    }

    fn chunks(
        &mut self,
        mut length: usize,
        mut consume: impl FnMut(&[u8]) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        while length > 0 {
            if self.peek()?.is_none() {
                return Err(malformed("unexpected EOF in COPY data"));
            }
            let take = length.min(self.end - self.start);
            consume(&self.buffer[self.start..self.start + take])?;
            self.start += take;
            length -= take;
        }
        Ok(())
    }
}

fn malformed(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "22P04".into(),
        message: message.into(),
    }
}
