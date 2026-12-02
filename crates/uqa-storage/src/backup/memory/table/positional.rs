//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Positional table fields in released memory images.

use super::{
    invalid, DecodedMemoryTableMetadata, MemoryRelationIdentities, MemoryTableProperties,
    MemoryTableStatistics,
};
use crate::StorageBackendResult;
use uqa_core::{
    image_io::AsyncImageInput,
    memory::{Budgeted, MemoryReservation},
};

async fn optional_oid(input: &mut AsyncImageInput<'_>) -> StorageBackendResult<Option<u32>> {
    Ok(if input.flag().await? {
        Some(u32::from_le_bytes(input.array().await?))
    } else {
        None
    })
}

pub(super) async fn read(
    mut input: AsyncImageInput<'_>,
    memory: MemoryReservation,
) -> StorageBackendResult<Budgeted<DecodedMemoryTableMetadata>> {
    let object_id = input.array().await?;
    let storage_generation = input.array().await?;
    let catalog_oids = if input.flag().await? {
        Some(MemoryRelationIdentities {
            relation: u32::from_le_bytes(input.array().await?),
            row_type: optional_oid(&mut input).await?,
            array_type: optional_oid(&mut input).await?,
            rule: optional_oid(&mut input).await?,
        })
    } else {
        None
    };
    let persistence = input.array::<1>().await?[0];
    let on_commit = input.array::<1>().await?[0];
    if persistence > 1 || on_commit > 2 {
        return Err(invalid());
    }
    let properties = MemoryTableProperties {
        object_id,
        storage_generation,
        catalog_oids,
        persistence,
        on_commit,
        columns_declared: input.flag().await?,
        maps_integer_keys: input.flag().await?,
        statistics: MemoryTableStatistics {
            loaded: input.flag().await?,
            dirty: input.flag().await?,
        },
        next_id: u128::from_le_bytes(input.array().await?),
        last_tuple_location: None,
    };
    let fts_fields = input.text_list().await?;
    let analyzer = input.bytes().await?;
    let row_type_array_name = if input.flag().await? {
        let (name, reservation) = input.text().await?.into_parts();
        Budgeted::new(Some(name), reservation)
    } else {
        Budgeted::new(None, input.memory.empty_reservation())
    };
    input.end().await?;
    Ok(Budgeted::new(
        DecodedMemoryTableMetadata {
            properties,
            fts_fields,
            analyzer,
            row_type_array_name,
        },
        memory,
    ))
}
