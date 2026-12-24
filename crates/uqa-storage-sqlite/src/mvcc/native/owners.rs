//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Durable name-to-generation bindings. Exact standalone API names remain distinct from canonical SQL relation names.

use rusqlite::{
    params,
    types::{ToSqlOutput, ValueRef},
    Connection, OptionalExtension,
};
use uqa_core::memory::{BudgetedVec, MemoryError};
use uqa_storage::mvcc::{DatabaseId, VersionError};
use uqa_storage::read_control::StorageReadControl;

use super::{
    invalid, physical, NativeRecordFamily as Family, NativeRecordIdentity, NativeRecordOwner,
};
use crate::mvcc::PhysicalResult;

fn nonzero(value: ValueRef<'_>) -> PhysicalResult<[u8; 16]> {
    let ValueRef::Blob(bytes) = value else {
        return Err(invalid("native owner must be a BLOB").into());
    };
    let bytes: [u8; 16] = bytes
        .try_into()
        .map_err(|_| invalid("invalid native owner length"))?;
    if bytes == [0; 16] {
        return Err(invalid("native owner cannot be zero").into());
    }
    Ok(bytes)
}

pub(super) fn allocate(value: ValueRef<'_>) -> PhysicalResult<[u8; 16]> {
    if let ValueRef::Blob(bytes) = value {
        if !bytes.is_empty() && bytes != [0; 16] {
            return nonzero(value);
        }
    } else {
        return nonzero(value);
    }
    let mut bytes = [0; 16];
    while bytes == [0; 16] {
        getrandom::fill(&mut bytes).map_err(|error| {
            VersionError::Storage(
                crate::SQLiteError::Io(std::io::Error::other(error.to_string())).into(),
            )
        })?;
    }
    Ok(bytes)
}

pub(super) fn embedded_owner(
    (identity, generation): (usize, usize),
    values: &[ValueRef<'_>],
) -> PhysicalResult<NativeRecordOwner> {
    Ok(NativeRecordOwner::Object {
        identity: nonzero(values[identity])?,
        generation: nonzero(values[generation])?,
    })
}

pub(super) fn canonical_name(
    values: &[ValueRef<'_>],
    control: &StorageReadControl,
) -> PhysicalResult<BudgetedVec<u8>> {
    let schema = values[0]
        .as_str()
        .map_err(|_| invalid("native definition schema must be text"))?;
    let relation = values[1]
        .as_str()
        .map_err(|_| invalid("native definition name must be text"))?;
    let reserve = schema
        .len()
        .checked_add(relation.len())
        .and_then(|size| size.checked_mul(5))
        .and_then(|size| size.checked_add(16))
        .ok_or(VersionError::from(MemoryError::SizeOverflow))?;
    let _render = control
        .memory()
        .reserve(reserve)
        .map_err(VersionError::from)?;
    let rendered = uqa_storage::RelationIdentity::new(schema, relation).qualified_name();
    let mut name = BudgetedVec::new(control.memory());
    name.extend_from_slice(rendered.as_bytes())
        .map_err(VersionError::from)?;
    Ok(name)
}

pub(super) fn lookup(
    connection: &Connection,
    name: ValueRef<'_>,
    control: &StorageReadControl,
) -> PhysicalResult<Option<NativeRecordOwner>> {
    let _bindings = physical::reserve_values(&[name], control)?;
    let mut statement = connection.prepare_cached(
        "SELECT object_id, generation FROM _uqa_mvcc_native_owners WHERE name = ?1",
    )?;
    let mut rows = statement.query(params![ToSqlOutput::Borrowed(name)])?;
    rows.next()?
        .map(|row| {
            Ok(NativeRecordOwner::Object {
                identity: nonzero(row.get_ref(0)?)?,
                generation: nonzero(row.get_ref(1)?)?,
            })
        })
        .transpose()
}

/// The owner bindings of table names read while the binding table does not change, so the rows of one table share one read.
#[derive(Default)]
pub(super) struct TableOwners {
    known: Vec<(Box<[u8]>, Option<NativeRecordOwner>)>,
}

impl TableOwners {
    /// Names remembered at once. A commit writes few tables; a later name is read each time.
    const NAMES: usize = 8;
    /// A longer name is read each time, which bounds what the bindings retain.
    const NAME_BYTES: usize = 256;

    fn lookup(
        &mut self,
        connection: &Connection,
        name: ValueRef<'_>,
        control: &StorageReadControl,
    ) -> PhysicalResult<Option<NativeRecordOwner>> {
        let ValueRef::Text(bytes) = name else {
            return lookup(connection, name, control);
        };
        if let Some((_, owner)) = self.known.iter().find(|(known, _)| **known == *bytes) {
            return Ok(*owner);
        }
        let owner = lookup(connection, name, control)?;
        if self.known.len() < Self::NAMES && bytes.len() <= Self::NAME_BYTES {
            self.known.push((bytes.into(), owner));
        }
        Ok(owner)
    }
}

pub(super) fn for_row(
    connection: &Connection,
    database: DatabaseId,
    family: Family,
    values: &[ValueRef<'_>],
    control: &StorageReadControl,
) -> PhysicalResult<NativeRecordOwner> {
    table_owner(
        &mut TableOwners::default(),
        connection,
        database,
        family,
        values,
        control,
    )
}

fn table_owner(
    owners: &mut TableOwners,
    connection: &Connection,
    database: DatabaseId,
    family: Family,
    values: &[ValueRef<'_>],
    control: &StorageReadControl,
) -> PhysicalResult<NativeRecordOwner> {
    if !family.layout().object_owned {
        return Ok(NativeRecordOwner::Database(database));
    }
    if let Some(columns) = family.layout().embedded_owner_columns() {
        return embedded_owner(columns, values);
    }
    let column = family
        .layout()
        .columns
        .iter()
        .position(|column| *column == "table_name")
        .expect("table-owned layout");
    owners
        .lookup(connection, values[column], control)?
        .ok_or_else(|| invalid("native row has no table owner").into())
}

pub(super) fn validate(
    connection: &Connection,
    database: DatabaseId,
    identity: NativeRecordIdentity,
    values: &[ValueRef<'_>],
    control: &StorageReadControl,
) -> PhysicalResult<()> {
    validate_among(
        &mut TableOwners::default(),
        connection,
        database,
        identity,
        values,
        control,
    )
}

/// [`validate`] for one of many rows validated while the owner bindings do not change.
pub(super) fn validate_among(
    owners: &mut TableOwners,
    connection: &Connection,
    database: DatabaseId,
    identity: NativeRecordIdentity,
    values: &[ValueRef<'_>],
    control: &StorageReadControl,
) -> PhysicalResult<()> {
    let family = identity.family();
    if family.is_standalone_graph() && family != Family::StandaloneGraphScopes {
        super::standalone_graph::validate_owner(connection, values, control)?;
    }
    if matches!(
        family,
        Family::GraphLookups | Family::StandaloneGraphLookups
    ) {
        super::graph_lookup::validate_row(connection, family, values, control)?;
    }
    if table_owner(owners, connection, database, family, values, control)? != identity.owner() {
        return Err(invalid("native row targets a different active owner generation").into());
    }
    if family == Family::RetiredHeaps {
        // A transaction can also rename the relation. The generation must no
        // longer be bound under any name when its retirement becomes visible.
        let bound: bool = connection.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM _uqa_mvcc_native_owners WHERE object_id = ?1 AND generation = ?2)"
        )?.query_row(params![ToSqlOutput::Borrowed(values[1]), ToSqlOutput::Borrowed(values[2])], |row| row.get(0))?;
        if bound {
            return Err(invalid("retired native heap still has an active binding").into());
        }
        super::heap::validate_binding(connection, values[0], identity.owner(), control)?;
    }
    if family == Family::Tables {
        let name = canonical_name(values, control)?;
        if lookup(connection, ValueRef::Text(&name), control)? != Some(identity.owner()) {
            return Err(invalid("native table definition disagrees with its owner binding").into());
        }
        let _bindings = crate::read_control::reserve_bindings(control, &[&name])?;
        if !connection.query_row(
            "SELECT catalog_owned = 1 FROM _uqa_mvcc_native_owners WHERE name = ?1",
            params![std::str::from_utf8(&name).expect("canonical UTF-8 name")],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(invalid("native table definition requires a catalog-owned binding").into());
        }
    }
    if family == Family::TableOwners {
        let owner = NativeRecordOwner::Object {
            identity: nonzero(values[1])?,
            generation: nonzero(values[2])?,
        };
        let marker =
            NativeRecordIdentity::new(Family::RetiredHeaps, owner)?.encode_key(&[], control)?;
        if crate::mvcc::codec::head(connection, &marker)?.is_some() {
            return Err(invalid("cannot bind a retired native heap").into());
        }
        super::heap::validate_binding(connection, values[0], owner, control)?;
        if !matches!(values[3], ValueRef::Integer(0 | 1)) {
            return Err(invalid("invalid native table owner kind").into());
        }
        if values[3] == ValueRef::Integer(1) {
            let name = values[0]
                .as_str()
                .map_err(|_| invalid("native owner name is not text"))?;
            let _names = control
                .memory()
                .reserve(
                    name.len()
                        .checked_mul(4)
                        .ok_or(VersionError::from(MemoryError::SizeOverflow))?,
                )
                .map_err(VersionError::from)?;
            let relation = uqa_storage::RelationIdentity::from_legacy_name(name)
                .map_err(|_| invalid("invalid native catalog owner name"))?;
            if relation.qualified_name() != name {
                return Err(invalid("catalog owner name is not canonical").into());
            }
            let key = super::encode_row(
                &[
                    ValueRef::Text(relation.schema.as_bytes()),
                    ValueRef::Text(relation.name.as_bytes()),
                ],
                control,
            )?;
            let row = physical::get(connection, Family::Tables.layout(), &key, control)?
                .ok_or_else(|| invalid("catalog owner lacks its table definition"))?;
            let columns = super::decode_row(&row, Family::Tables.layout().columns.len(), control)?;
            if embedded_owner(
                Family::Tables
                    .layout()
                    .embedded_owner_columns()
                    .expect("table owner columns"),
                &columns,
            )? != owner
            {
                return Err(invalid("catalog owner disagrees with table definition").into());
            }
        }
    }
    Ok(())
}

pub(super) fn seed(connection: &Connection, control: &StorageReadControl) -> PhysicalResult<()> {
    for family in [Family::Tables, Family::Sequences] {
        let layout = family.layout();
        physical::visit(connection, layout, control, |values| {
            let (id_slot, generation_slot) = layout
                .embedded_owner_columns()
                .expect("definition owner columns");
            let id = allocate(values[id_slot])?;
            let generation = allocate(values[generation_slot])?;
            if values[id_slot] != ValueRef::Blob(&id)
                || values[generation_slot] != ValueRef::Blob(&generation)
            {
                let mut updated = BudgetedVec::new(control.memory());
                updated
                    .extend_from_slice(values)
                    .map_err(VersionError::from)?;
                updated[id_slot] = ValueRef::Blob(&id);
                updated[generation_slot] = ValueRef::Blob(&generation);
                physical::upsert(connection, layout, &updated, control)?;
            }
            if family == Family::Tables {
                let name = canonical_name(values, control)?;
                physical::upsert(
                    connection,
                    Family::TableOwners.layout(),
                    &[
                        ValueRef::Text(&name),
                        ValueRef::Blob(&id),
                        ValueRef::Blob(&generation),
                        ValueRef::Integer(1),
                    ],
                    control,
                )?;
            }
            Ok(())
        })?;
    }
    for family in Family::all() {
        let layout = family.layout();
        let Some(column) = layout
            .columns
            .iter()
            .position(|column| *column == "table_name")
        else {
            continue;
        };
        physical::visit(connection, layout, control, |values| {
            if lookup(connection, values[column], control)?.is_none() {
                let id = allocate(ValueRef::Blob(&[]))?;
                let generation = allocate(ValueRef::Blob(&[]))?;
                physical::upsert(
                    connection,
                    Family::TableOwners.layout(),
                    &[
                        values[column],
                        ValueRef::Blob(&id),
                        ValueRef::Blob(&generation),
                        ValueRef::Integer(0),
                    ],
                    control,
                )?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// A change of owner must account for each physical row. A heap retirement
/// covers all projected rows of that generation. Other rows require individual
/// entries in the evaluated batch.
pub(super) fn validate_retirement(
    connection: &Connection,
    name: ValueRef<'_>,
    control: &StorageReadControl,
) -> PhysicalResult<()> {
    let owner = lookup(connection, name, control)?
        .ok_or_else(|| invalid("retired table lacks an owner"))?;
    let discard = super::heap::retired(connection, name, owner)?;
    let slot = super::heap::address(
        connection,
        name.as_str().map_err(|_| invalid("invalid owner name"))?,
        owner,
        control,
    )?;
    for family in Family::all() {
        if discard && family.heap_projection() {
            continue;
        }
        let name = if family.heap_projection() {
            slot.as_ref()
                .map_or(name, |slot| ValueRef::Text(slot.as_bytes()))
        } else {
            name
        };
        let layout = family.layout();
        if !layout.columns.contains(&"table_name") {
            continue;
        }
        control.cancellation().check().map_err(VersionError::from)?;
        let arguments = layout
            .primary_key
            .iter()
            .map(|&slot| format!("source.\"{}\"", layout.columns[slot]))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("SELECT EXISTS(SELECT 1 FROM {} AS source WHERE source.table_name = ?1 AND NOT EXISTS(SELECT 1 FROM _uqa_mvcc_native_expected AS expected WHERE expected.family = {} AND expected.physical_key = __uqa_mvcc_native_key({}, {arguments}) AND expected.old_key IS NOT NULL))", layout.table, family.id(), family.id());
        let _bindings = physical::reserve_values(&[name], control)?;
        if connection.query_row(&sql, params![ToSqlOutput::Borrowed(name)], |row| {
            row.get::<_, bool>(0)
        })? {
            return Err(
                invalid("native owner change omits live rows from its old generation").into(),
            );
        }
    }
    let ValueRef::Text(bytes) = name else {
        return Err(invalid("native owner name is not text").into());
    };
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("invalid owner name"))?;
    let _names = control
        .memory()
        .reserve(
            bytes
                .len()
                .checked_mul(4)
                .ok_or(VersionError::from(MemoryError::SizeOverflow))?,
        )
        .map_err(VersionError::from)?;
    if let Ok(relation) = uqa_storage::RelationIdentity::from_legacy_name(text) {
        if relation.qualified_name() == text {
            let omitted: Option<bool> = connection.query_row("SELECT NOT EXISTS(SELECT 1 FROM _uqa_mvcc_native_expected WHERE family = ?3 AND physical_key = __uqa_mvcc_native_key(?3, ?1, ?2) AND old_key IS NOT NULL) FROM _tables WHERE schema_name = ?1 AND relation_name = ?2", params![relation.schema, relation.name, Family::Tables.id()], |row| row.get(0)).optional()?;
            if omitted == Some(true) {
                return Err(invalid("native owner change omits its table definition").into());
            }
        }
    }
    Ok(())
}
