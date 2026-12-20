//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Persistent type declarations retain their own decoded names and recursive payloads.

use super::ColumnType;
use crate::SQLError;
use uqa_core::{
    json::JSONToken,
    memory::{Produced, ProductionControl},
};

mod fields;
mod references;

use crate::ast::stored_input::{invalid, number, optional, unit, Input, InputError};

impl ColumnType {
    /// Read the existing stored JSON representation, admitting every temporary and output allocation before construction. This decodes the declaration; catalog identity and type validation remain with their existing owners.
    pub fn from_stored_json_with_control(
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, SQLError> {
        let mut input = Input::new(text, *control);
        let token = input.next()?;
        let value = input.column(token)?;
        input.end()?;
        Ok(value)
    }
}

impl<'a> Input<'a, '_> {
    pub(crate) fn column(
        &mut self,
        first: JSONToken<'a>,
    ) -> Result<Produced<ColumnType>, InputError> {
        let (tag, object) = self.tag(first)?;
        let value = if let Ok(value) = unit::<ColumnType>(&tag) {
            if object && self.next()? != JSONToken::Null {
                return Err(invalid());
            }
            self.finish(value)?
        } else {
            if !object {
                return Err(invalid());
            }
            let token = self.next()?;
            self.payload(&tag, token)?
        };
        self.close_tag(object)?;
        Ok(value)
    }

    fn payload(
        &mut self,
        tag: &str,
        token: JSONToken<'a>,
    ) -> Result<Produced<ColumnType>, InputError> {
        let scalar = match tag {
            "Named" => {
                let (name, memory) = self.text(token)?.into_parts();
                return Ok(self.control.finish(ColumnType::Named(name), memory)?);
            }
            "Array" => {
                let element = self.column(token)?;
                return Ok(ColumnType::array_with_control(element, &self.control)?);
            }
            "Domain" => return self.domain(token),
            "Base" | "Shell" | "Enum" | "Composite" | "DeclaredRange" | "DeclaredMultirange" => {
                return self.reference(tag, token);
            }
            "Numeric" => self.numeric(token)?,
            "IntervalWithFields" => self.interval(token)?,
            "Varchar" => ColumnType::Varchar(optional(token)?),
            "Bit" => ColumnType::Bit(optional(token)?),
            "VarBit" => ColumnType::VarBit(optional(token)?),
            "Character" => ColumnType::Character(number(token)?),
            "TimePrecision" => ColumnType::TimePrecision(number(token)?),
            "TimeTzPrecision" => ColumnType::TimeTzPrecision(number(token)?),
            "TimestampPrecision" => ColumnType::TimestampPrecision(number(token)?),
            "TimestampTzPrecision" => ColumnType::TimestampTzPrecision(number(token)?),
            "Vector" => ColumnType::Vector(number(token)?),
            "Tensor" => ColumnType::Tensor(number(token)?),
            "Pseudo" => ColumnType::Pseudo(unit(&self.unit_tag(token)?)?),
            "Statistics" => ColumnType::Statistics(unit(&self.unit_tag(token)?)?),
            "Range" => ColumnType::Range(unit(&self.unit_tag(token)?)?),
            "Multirange" => ColumnType::Multirange(unit(&self.unit_tag(token)?)?),
            _ => return Err(invalid()),
        };
        self.finish(scalar)
    }

    fn finish(&self, value: ColumnType) -> Result<Produced<ColumnType>, InputError> {
        Ok(self
            .control
            .finish(value, self.control.empty_reservation())?)
    }
}

#[cfg(test)]
mod tests;
