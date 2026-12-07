//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Controlled JSON input for durable role identities and bound relation ACL paths.

mod fields;
mod legacy;
mod paths;
pub mod projected;
pub mod schema;
pub mod sequence;
pub use legacy::{legacy_column_entries, legacy_entries};

use super::TablePrivileges;
use crate::{
    catalog_role::{BoundACLEntry, RoleIdentity},
    json::{decode_json_string, JsonReadError, JsonReader, JsonToken},
    memory::{Budgeted, BudgetedVec, MemoryBudget, OwnedMap},
    CancellationToken,
};

type Entry = BoundACLEntry<TablePrivileges>;
type Columns = OwnedMap<String, Vec<Entry>>;
type Result<T> = std::result::Result<T, JsonReadError>;

/// Decode the existing role-identity JSON shape without constructing an intermediate value tree. Identity validity remains the catalog validator's responsibility.
pub fn role_identity(
    bytes: &[u8],
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<RoleIdentity> {
    let mut tokens = reader(bytes, memory, cancellation);
    let mut input = Input::new(&mut tokens, memory, cancellation);
    let token = input.next()?;
    let role = input.role(token)?;
    input.end()?;
    Ok(role)
}

/// Decode an optional ordered relation ACL. Every entry buffer is admitted before allocation; explicit null and empty ACLs remain distinct.
pub fn entries(
    bytes: &[u8],
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<Budgeted<Option<Vec<Entry>>>> {
    let mut tokens = reader(bytes, memory, cancellation);
    let mut input = Input::new(&mut tokens, memory, cancellation);
    let token = input.next()?;
    let value = input.optional_acl(token)?;
    input.end()?;
    Ok(value)
}

/// Consume one optional ACL after its first token was read from the supplied enclosing stream, leaving the following token unread. The enclosing reader owns its syntax policy; durable catalog envelopes use ignored-string escape handling for discarded fields. Typed ACL fields retain strict validation and their original memory owner.
pub fn entries_from_token<'a, 'c>(
    first: JsonToken<'a>,
    reader: &mut JsonReader<'a, 'c>,
    memory: &'c MemoryBudget,
    cancellation: &'c CancellationToken,
) -> Result<Budgeted<Option<Vec<Entry>>>> {
    cancellation.check()?;
    let value = Input::new(reader, memory, cancellation).optional_acl(first)?;
    cancellation.check()?;
    Ok(value)
}

/// Read one address inside an independently versioned catalog row.
pub fn tuple_location_from_token<'a, 'c>(
    first: JsonToken<'a>,
    reader: &mut JsonReader<'a, 'c>,
    memory: &'c MemoryBudget,
    cancellation: &'c CancellationToken,
) -> Result<crate::TupleLocation> {
    cancellation.check()?;
    Input::new(reader, memory, cancellation).tuple_location(first)
}

/// Decode a column ACL map with the existing last-value collision rule. Original names and path buffers enter the final map once; replacement releases the superseded buffer's reservation.
pub fn column_entries(
    bytes: &[u8],
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<Budgeted<Columns>> {
    let mut tokens = reader(bytes, memory, cancellation);
    let mut input = Input::new(&mut tokens, memory, cancellation);
    if input.next()? != JsonToken::StartObject {
        return Err(invalid("expected a column ACL map"));
    }
    let mut reservation = memory.empty_reservation();
    let mut columns = Columns::new();
    loop {
        let token = input.next()?;
        if token == JsonToken::EndObject {
            break;
        }
        let JsonToken::Key(name) = token else {
            return Err(invalid("expected a column ACL name"));
        };
        let name = decode_json_string(name, memory, cancellation)?;
        let token = input.next()?;
        let entries = input.acl(token)?;
        if let Some(previous) = columns.get_mut(name.as_str()) {
            let bytes = previous.capacity() * size_of::<Entry>();
            let (entries, lease) = entries.into_parts();
            *previous = entries;
            drop(reservation.split(bytes));
            reservation.absorb(lease);
        } else {
            reservation.grow(Columns::entry_bytes())?;
            let (name, name_memory) = name.into_parts();
            let (entries, entries_memory) = entries.into_parts();
            reservation.absorb(name_memory);
            reservation.absorb(entries_memory);
            columns.insert(name, entries);
        }
    }
    input.end()?;
    Ok(Budgeted::new(columns, reservation))
}

fn reader<'a, 'c>(
    bytes: &'a [u8],
    memory: &MemoryBudget,
    cancellation: &'c CancellationToken,
) -> JsonReader<'a, 'c> {
    JsonReader::from_slice(bytes, memory, cancellation).with_ignored_string_escapes()
}

struct Input<'a, 'c, 'r> {
    reader: &'r mut JsonReader<'a, 'c>,
    memory: &'c MemoryBudget,
    cancellation: &'c CancellationToken,
    projection: Option<&'a [u8]>,
    range: std::ops::Range<usize>,
}

trait PrivilegeInput: Default {
    fn read<'a>(input: &mut Input<'a, '_, '_>, value: JsonToken<'a>) -> Result<Self>;
}

impl PrivilegeInput for TablePrivileges {
    fn read<'a>(input: &mut Input<'a, '_, '_>, value: JsonToken<'a>) -> Result<Self> {
        input.privileges(value)
    }
}

impl<'a, 'c, 'r> Input<'a, 'c, 'r> {
    fn new(
        reader: &'r mut JsonReader<'a, 'c>,
        memory: &'c MemoryBudget,
        cancellation: &'c CancellationToken,
    ) -> Self {
        Self {
            reader,
            memory,
            cancellation,
            projection: None,
            range: 0..0,
        }
    }

    fn tuple_location(&mut self, token: JsonToken<'a>) -> Result<crate::TupleLocation> {
        if token != JsonToken::StartArray {
            return Err(invalid("invalid catalog tuple location"));
        }
        let block = self.next()?;
        let block = self.number(block)?;
        let offset = self.next()?;
        let offset = self.number(offset)?;
        let location = crate::TupleLocation::try_from((block, offset)).map_err(invalid)?;
        if self.next()? != JsonToken::EndArray {
            return Err(invalid("invalid catalog tuple location"));
        }
        Ok(location)
    }

    fn optional_acl(&mut self, token: JsonToken<'a>) -> Result<Budgeted<Option<Vec<Entry>>>> {
        if token == JsonToken::Null {
            Ok(Budgeted::new(None, self.memory.empty_reservation()))
        } else {
            let (entries, memory) = self.acl(token)?.into_parts();
            Ok(Budgeted::new(Some(entries), memory))
        }
    }

    fn next(&mut self) -> Result<JsonToken<'a>> {
        let event = self
            .reader
            .next_event()?
            .ok_or_else(|| invalid("unexpected end of authority JSON"))?;
        self.range = event.range;
        Ok(event.token)
    }

    fn end(&mut self) -> Result<()> {
        if self.reader.next_event()?.is_some() {
            return Err(invalid("trailing authority JSON"));
        }
        self.cancellation.check()?;
        Ok(())
    }

    fn role(&mut self, token: JsonToken<'a>) -> Result<RoleIdentity> {
        let mut oid = 0;
        let mut object_id = [0; 16];
        self.fields(
            token,
            ["oid", "object_id"],
            [true; 2],
            |input, index, value| {
                match index {
                    0 => oid = input.number(value)?,
                    1 => object_id = input.identity(value)?,
                    _ => unreachable!(),
                }
                Ok(())
            },
        )?;
        Ok(RoleIdentity { oid, object_id })
    }

    fn identity(&mut self, token: JsonToken<'a>) -> Result<[u8; 16]> {
        if token != JsonToken::StartArray {
            return Err(invalid("expected a catalog incarnation array"));
        }
        let mut identity = [0; 16];
        for byte in &mut identity {
            let value = self.next()?;
            *byte = self.number(value)?;
        }
        if self.next()? != JsonToken::EndArray {
            return Err(invalid("invalid catalog incarnation width"));
        }
        Ok(identity)
    }

    fn acl(&mut self, token: JsonToken<'a>) -> Result<Budgeted<Vec<Entry>>> {
        self.acl_with(token, |input, token| {
            Ok(Budgeted::new(
                input.entry(token)?,
                input.memory.empty_reservation(),
            ))
        })
    }

    fn acl_with<T>(
        &mut self,
        token: JsonToken<'a>,
        mut entry: impl FnMut(&mut Self, JsonToken<'a>) -> Result<Budgeted<T>>,
    ) -> Result<Budgeted<Vec<T>>> {
        if token != JsonToken::StartArray {
            return Err(invalid("expected an ACL path array"));
        }
        let mut payloads = self.memory.empty_reservation();
        let mut entries = BudgetedVec::new(self.memory);
        loop {
            let token = self.next()?;
            if token == JsonToken::EndArray {
                break;
            }
            let value = entry(self, token)?;
            entries.reserve(1)?;
            let (value, memory) = value.into_parts();
            payloads.absorb(memory);
            entries.push(value)?;
        }
        let (entries, memory) = entries.into_parts();
        payloads.absorb(memory);
        Ok(Budgeted::new(entries, payloads))
    }

    fn entry<P: PrivilegeInput>(&mut self, token: JsonToken<'a>) -> Result<BoundACLEntry<P>> {
        let mut role = None;
        let mut grantor = RoleIdentity::BOOTSTRAP;
        let mut privileges = P::default();
        let mut grant_options = P::default();
        self.fields(
            token,
            ["role", "grantor", "privileges", "grant_options"],
            [true; 4],
            |input, index, value| {
                match index {
                    0 if value == JsonToken::Null => (),
                    0 => role = Some(input.role(value)?),
                    1 => grantor = input.role(value)?,
                    2 => privileges = P::read(input, value)?,
                    3 => grant_options = P::read(input, value)?,
                    _ => unreachable!(),
                }
                Ok(())
            },
        )?;
        Ok(BoundACLEntry {
            role,
            grantor,
            privileges,
            grant_options,
        })
    }

    fn privileges(&mut self, token: JsonToken<'a>) -> Result<TablePrivileges> {
        let mut flags = [false; 8];
        self.fields(
            token,
            [
                "select",
                "insert",
                "update",
                "delete",
                "truncate",
                "references",
                "trigger",
                "maintain",
            ],
            [false; 8],
            |_, index, value| {
                let JsonToken::Bool(value) = value else {
                    return Err(invalid("expected a privilege flag"));
                };
                flags[index] = value;
                Ok(())
            },
        )?;
        let [select, insert, update, delete, truncate, references, trigger, maintain] = flags;
        Ok(TablePrivileges {
            select,
            insert,
            update,
            delete,
            truncate,
            references,
            trigger,
            maintain,
        })
    }

    fn number<T: serde::de::DeserializeOwned + std::str::FromStr>(
        &self,
        token: JsonToken<'_>,
    ) -> Result<T> {
        if self.projection.is_some() {
            projected::integer(token)
        } else {
            number(token)
        }
    }
}

fn number<T: serde::de::DeserializeOwned>(token: JsonToken<'_>) -> Result<T> {
    let JsonToken::Number(value) = token else {
        return Err(invalid("expected an integer authority field"));
    };
    // Fixed-width scalar decoding preserves the durable numeric classification without string or container scratch.
    serde_json::from_str(value).map_err(|error| invalid(error.to_string()))
}

fn invalid(reason: impl Into<String>) -> JsonReadError {
    JsonReadError::Malformed {
        kind: "relation authority",
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests;
