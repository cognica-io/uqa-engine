//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored maintenance fields become inline counters through the borrowed JSON grammar.

use super::StatisticsMaintenance;
use crate::{
    catalog::input::{metadata, strings, CatalogInputLimits},
    read_control::StorageReadControl,
    CatalogFacade, StorageBackendResult,
};
use uqa_core::{
    image_io::AsyncImageInput,
    json::{decode_json_string_with_work, JSONReadError, JSONReader, JSONToken},
    memory::{Budgeted, ProductionControl},
};

const FIELDS: [&str; 11] = [
    "object_id",
    "generation",
    "changes",
    "dirty_since_ms",
    "analyzed_rows",
    "statistics_format",
    "analyzed_at",
    "analysis_generation",
    "relation_rows",
    "relation_pages",
    "covered_changes",
];

impl StatisticsMaintenance {
    /// Read one selected metadata record under its original allowance and cancellation. Absent state and a different stored relation identity retain the ordinary loader's default; malformed state still fails before identity selection.
    pub async fn load_for_from(
        catalog: &dyn CatalogFacade,
        table: &str,
        object_id: [u8; 16],
        limits: CatalogInputLimits,
        control: &StorageReadControl,
        input: &mut AsyncImageInput<'_>,
    ) -> StorageBackendResult<Self> {
        let Some(json) =
            metadata::read_from(catalog, Self::KEY_PREFIX, table, limits, control, input).await?
        else {
            return Ok(Self::default());
        };
        Ok(Self::from_stored_from(json, control, input)
            .await?
            .for_object(object_id))
    }

    /// Consume the admitted stored text without a JSON value tree. Known fields preserve struct defaults, positional input, duplicate rejection and unsigned integer semantics; unknown values use the original ignored-value grammar. No source payload survives the inline result.
    pub async fn from_stored_from(
        json: Budgeted<String>,
        control: &StorageReadControl,
        input: &mut AsyncImageInput<'_>,
    ) -> StorageBackendResult<Self> {
        read(&json, control, input)
            .await
            .map_err(strings::json_error)
    }
}

async fn read(
    json: &str,
    control: &StorageReadControl,
    input: &mut AsyncImageInput<'_>,
) -> Result<StatisticsMaintenance, JSONReadError> {
    let production =
        ProductionControl::new(control.memory(), control.cancellation(), input.cancellation);
    let mut work = metadata::RetainedWork { control, input };
    let mut reader = JSONReader::with_control(json, &production).with_ignored_string_escapes();
    let object = match next(&mut reader, &mut work).await? {
        JSONToken::StartObject => true,
        JSONToken::StartArray => false,
        _ => return Err(JSONReadError::InvalidJson),
    };
    let mut state = StatisticsMaintenance::default();
    let mut seen = [false; FIELDS.len()];
    let mut position = 0;
    loop {
        let token = next(&mut reader, &mut work).await?;
        if matches!(
            (object, token),
            (true, JSONToken::EndObject) | (false, JSONToken::EndArray)
        ) {
            break;
        }
        let selected = if object {
            let JSONToken::Key(key) = token else {
                return Err(JSONReadError::InvalidJson);
            };
            let key = decode_json_string_with_work(key, &production, &mut work).await?;
            FIELDS.iter().position(|name| *name == key.as_str())
        } else {
            if position == FIELDS.len() {
                return Err(JSONReadError::InvalidJson);
            }
            position += 1;
            Some(position - 1)
        };
        if selected.is_some_and(|index| seen[index]) {
            return Err(JSONReadError::InvalidJson);
        }
        let value = if object {
            next(&mut reader, &mut work).await?
        } else {
            token
        };
        let Some(index) = selected else {
            skip(value, &mut reader, &mut work).await?;
            continue;
        };
        seen[index] = true;
        match index {
            0 => state.object_id = object_id(value, &mut reader, &mut work).await?,
            1 => state.generation = number(value)?,
            2 => state.changes = number(value)?,
            3 => state.dirty_since_ms = number(value)?,
            4 => state.analyzed_rows = optional_number(value)?,
            5 => {
                state.statistics_format =
                    u32::try_from(number(value)?).map_err(|_| JSONReadError::InvalidJson)?;
            }
            6 => state.analyzed_at = optional_number(value)?,
            7 => state.analysis_generation = optional_number(value)?,
            8 => state.relation_rows = optional_number(value)?,
            9 => {
                state.relation_pages = optional_number(value)?
                    .map(u32::try_from)
                    .transpose()
                    .map_err(|_| JSONReadError::InvalidJson)?;
            }
            10 => state.covered_changes = number(value)?,
            _ => unreachable!(),
        }
    }
    if reader.next_event_with_work(&mut work).await?.is_some() {
        return Err(JSONReadError::InvalidJson);
    }
    production.check_cancellation()?;
    Ok(state)
}

async fn next<'a>(
    reader: &mut JSONReader<'a, '_>,
    input: &mut metadata::RetainedWork<'_, '_>,
) -> Result<JSONToken<'a, &'a [u8]>, JSONReadError> {
    reader
        .next_event_with_work(input)
        .await?
        .map(|event| event.token)
        .ok_or(JSONReadError::InvalidJson)
}

fn number(value: JSONToken<'_, &[u8]>) -> Result<u64, JSONReadError> {
    let JSONToken::Number(bytes) = value else {
        return Err(JSONReadError::InvalidJson);
    };
    // Valid JSON integers have no leading zeros. Every representable u64 fits in twenty bytes; the public typed decoder retains float, exponent and negative-zero rejection.
    if bytes.len() > 20 {
        return Err(JSONReadError::InvalidJson);
    }
    serde_json::from_slice(bytes).map_err(|_| JSONReadError::InvalidJson)
}

fn optional_number(value: JSONToken<'_, &[u8]>) -> Result<Option<u64>, JSONReadError> {
    if value == JSONToken::Null {
        Ok(None)
    } else {
        number(value).map(Some)
    }
}

async fn object_id(
    first: JSONToken<'_, &[u8]>,
    reader: &mut JSONReader<'_, '_>,
    input: &mut metadata::RetainedWork<'_, '_>,
) -> Result<Option<[u8; 16]>, JSONReadError> {
    if first == JSONToken::Null {
        return Ok(None);
    }
    if first != JSONToken::StartArray {
        return Err(JSONReadError::InvalidJson);
    }
    let mut identity = [0; 16];
    for byte in &mut identity {
        *byte = u8::try_from(number(next(reader, input).await?)?)
            .map_err(|_| JSONReadError::InvalidJson)?;
    }
    if next(reader, input).await? != JSONToken::EndArray {
        return Err(JSONReadError::InvalidJson);
    }
    Ok(Some(identity))
}

async fn skip(
    first: JSONToken<'_, &[u8]>,
    reader: &mut JSONReader<'_, '_>,
    input: &mut metadata::RetainedWork<'_, '_>,
) -> Result<(), JSONReadError> {
    let mut depth = usize::from(matches!(
        first,
        JSONToken::StartArray | JSONToken::StartObject
    ));
    while depth != 0 {
        match next(reader, input).await? {
            JSONToken::StartArray | JSONToken::StartObject => depth += 1,
            JSONToken::EndArray | JSONToken::EndObject => depth -= 1,
            _ => (),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
