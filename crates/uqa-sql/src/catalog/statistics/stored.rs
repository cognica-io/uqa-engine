//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stream statistics catalog records through the ordinary stored-expression reader.

use super::{
    StatisticsKeys, StatisticsObject, StatisticsObjects, StatisticsSample, StatisticsSamples,
};
use crate::{
    ast::{
        stored_input::{invalid, number, Input, Parts, Values},
        StatisticsKind,
    },
    SQLError,
};
use std::num::NonZeroU32;
use uqa_core::{json::JsonToken, memory::MemoryBudget, CancellationToken, RelationIdentity};

impl StatisticsObject {
    pub fn to_catalog_record(&self) -> Result<String, SQLError> {
        serde_json::to_string(&(
            self.oid,
            self.owner,
            self.table_oid,
            self.target,
            &self.keys.columns,
            &self.keys.expressions,
            &self.keys.kinds,
            self.samples.local.as_ref().map(StatisticsSample::fields),
            self.samples
                .inherited
                .as_ref()
                .map(StatisticsSample::fields),
        ))
        .map_err(|error| SQLError::Internal(format!("serialize statistics object: {error}")))
    }

    pub fn valid_name(name: &str) -> bool {
        // A pair of quoted SQL identifiers can double every embedded quote.
        let quoted = 2 * crate::catalog::name::MAX_BYTES + 2;
        name.len() <= 2 * quoted + 1
            && !name.contains('\0')
            && RelationIdentity::borrowed_reference(name).is_some_and(|r| r.schema.is_some())
    }
}

impl StatisticsObjects {
    pub fn read_catalog_record(
        &mut self,
        name: &str,
        text: &str,
        memory: &MemoryBudget,
        original: &CancellationToken,
        invoking: &CancellationToken,
    ) -> Result<NonZeroU32, SQLError> {
        let values = Values {
            memory,
            original,
            invoking,
        };
        let control = values.control();
        control.check()?;
        let reference = RelationIdentity::borrowed_reference(name).ok_or_else(invalid)?;
        let identity =
            reference.identity_with_control(reference.schema.ok_or_else(invalid)?, &control)?;
        if identity.name.len() > crate::catalog::name::MAX_BYTES
            || identity.schema.len() > crate::catalog::name::MAX_BYTES
            || crate::catalog::temporary_namespace::is_temporary_schema_name(&identity.schema)
            || *identity.qualified_name_with_control(&control)? != name
            || self.contains_key(&identity)
        {
            return Err(invalid().into());
        }
        let mut input = Input::new(text, control);
        let mut parts = Parts::new(control);
        let first = input.next()?;
        let mut fields = input.array_cursor(first)?;
        let oid = number(fields.next(&mut input)?.ok_or_else(invalid)?)?;
        let token = fields.next(&mut input)?.ok_or_else(invalid)?;
        let owner = input.stored_role_identity(token)?;
        let table_oid = number(fields.next(&mut input)?.ok_or_else(invalid)?)?;
        let token = fields.next(&mut input)?.ok_or_else(invalid)?;
        let target = if token == JsonToken::Null {
            None
        } else {
            Some(number(token)?)
        };
        let token = fields.next(&mut input)?.ok_or_else(invalid)?;
        let columns = parts.take(input.array(token, |input, token| {
            Ok(input
                .control
                .finish(number(token)?, input.control.empty_reservation())?)
        })?);
        let token = fields.next(&mut input)?.ok_or_else(invalid)?;
        let expressions = parts.take(input.array(token, |input, token| {
            input.schema_expression(token, &values)
        })?);
        let token = fields.next(&mut input)?.ok_or_else(invalid)?;
        let kinds = parts.take(input.array(token, |input, token| {
            let kind: StatisticsKind =
                serde_json::from_str(input.encoded(token)?.0).map_err(|_| invalid())?;
            Ok(input
                .control
                .finish(kind, input.control.empty_reservation())?)
        })?);
        let mut samples = StatisticsSamples::default();
        for inherited in [false, true] {
            let Some(token) = fields.next(&mut input)? else {
                if inherited {
                    return Err(invalid().into());
                }
                break;
            };
            if token == JsonToken::Null {
                continue;
            }
            samples.replace(
                inherited,
                StatisticsSample::read(&mut input, token, &values, &mut parts)?,
            );
        }
        if fields.next(&mut input)?.is_some() {
            return Err(invalid().into());
        }
        input.end()?;
        let row = StatisticsObject {
            oid,
            owner,
            table_oid,
            temporary: false,
            samples,
            target,
            keys: StatisticsKeys {
                columns,
                expressions,
                kinds,
            },
        };
        if !row.valid_definition() {
            return Err(invalid().into());
        }
        self.insert_image_entry(
            identity.into_budgeted().map_err(|_| invalid())?,
            parts.finish(row)?.into_budgeted().map_err(|_| invalid())?,
        )?;
        Ok(oid)
    }
}

impl StatisticsSample {
    fn read<'i, 'c>(
        input: &mut Input<'i, 'c>,
        token: JsonToken<'i>,
        values: &Values<'c>,
        parts: &mut Parts<'c>,
    ) -> Result<Self, SQLError> {
        let mut sample = input.array_cursor(token)?;
        let mut read = || -> Result<_, SQLError> {
            let token = sample.next(input)?.ok_or_else(invalid)?;
            Ok(parts.take(values.value(input, token)?))
        };
        let row = Self {
            ndistinct: read()?,
            dependencies: read()?,
            mcv: read()?,
            expressions: read()?,
        };
        if sample.next(input)?.is_some() {
            return Err(invalid().into());
        }
        Ok(row)
    }
}
