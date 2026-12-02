//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Structural component ordering for extensible memory images; logical slot completeness remains with the engine owner.

use super::{BackupError, BackupResult, DecodedMemoryImageAddress as Address, UnitKind};
use crate::backup::{DecodedMemoryTableUnit as TableUnit, MEMORY_IMAGE_RESOURCE_KINDS};
use uqa_core::image_io::ImageFieldLayout;

// The 0.7.0 writer always emitted these slots, including empty statistics.
const POSITIONAL_CATALOGS: u16 = 25;
const POSITIONAL_LAST_TABLE_SLOT: u8 = 9;

pub(super) fn end(previous: Option<&Address>, layout: ImageFieldLayout) -> BackupResult<()> {
    match previous {
        None => Err(invalid()),
        Some(Address::Catalog(slot))
            if layout == ImageFieldLayout::Positional && *slot != POSITIONAL_CATALOGS =>
        {
            Err(invalid())
        }
        Some(Address::Table {
            unit: TableUnit::Metadata(slot),
            ..
        }) if layout == ImageFieldLayout::Positional && *slot != POSITIONAL_LAST_TABLE_SLOT => {
            Err(invalid())
        }
        Some(_) => Ok(()),
    }
}

fn next_slot(
    layout: ImageFieldLayout,
    previous: u16,
    slot: u16,
    positional_last: u16,
) -> BackupResult<()> {
    match layout {
        ImageFieldLayout::Tagged if slot > previous => Ok(()),
        ImageFieldLayout::Positional
            if slot <= positional_last && previous.checked_add(1) == Some(slot) =>
        {
            Ok(())
        }
        _ => Err(invalid()),
    }
}

pub(super) fn next(
    previous: Option<&Address>,
    current: &Address,
    kind: UnitKind,
    layout: ImageFieldLayout,
) -> BackupResult<()> {
    // At least one catalog unit must precede resources and tables; slots are strictly increasing and nonzero.
    if let Address::Catalog(slot) = current {
        if kind != UnitKind::Metadata {
            return Err(invalid());
        }
        let previous = match previous {
            None => 0,
            Some(Address::Catalog(before)) => *before,
            _ => return Err(invalid()),
        };
        return next_slot(layout, previous, *slot, POSITIONAL_CATALOGS);
    }
    // Any non-catalog section requires at least one preceding catalog unit.
    if previous.is_none() {
        return Err(invalid());
    }
    let expected_kind = match current {
        Address::FieldAnalyzer { .. } => UnitKind::Resource,
        Address::Resource { kind, .. } if (1..=MEMORY_IMAGE_RESOURCE_KINDS).contains(kind) => {
            UnitKind::Resource
        }
        Address::Header | Address::Catalog(_) | Address::Resource { .. } => return Err(invalid()),
        Address::Table { unit, .. } => match unit {
            TableUnit::Metadata(_) | TableUnit::ValueIndex { document: None, .. } => {
                UnitKind::Metadata
            }
            TableUnit::Vector(_) => UnitKind::Artifact,
            TableUnit::Document(_)
            | TableUnit::Text(_)
            | TableUnit::ValueIndex {
                document: Some(_), ..
            } => UnitKind::Record,
        },
    };
    if kind != expected_kind {
        return Err(invalid());
    }
    let Address::Table {
        schema,
        relation,
        object,
        generation,
        unit,
    } = current
    else {
        return end(previous, layout);
    };
    let previous_unit = match previous {
        Some(Address::Table {
            schema: before_schema,
            relation: before_relation,
            object: before_object,
            generation: before_generation,
            unit: before_unit,
        }) if **schema == **before_schema && **relation == **before_relation => {
            if object != before_object || generation != before_generation {
                return Err(invalid());
            }
            Some(before_unit)
        }
        _ => {
            end(previous, layout)?;
            None
        }
    };
    match previous_unit {
        None => {
            // Every table starts with Metadata(0) (core table properties).
            if !matches!(unit, TableUnit::Metadata(0)) {
                return Err(invalid());
            }
            return Ok(());
        }
        Some(TableUnit::Metadata(before_slot)) => {
            if let TableUnit::Metadata(slot) = unit {
                return next_slot(
                    layout,
                    u16::from(*before_slot),
                    u16::from(*slot),
                    u16::from(POSITIONAL_LAST_TABLE_SLOT),
                );
            }
            end(previous, layout)?;
        }
        Some(_) => {
            // Table metadata units may not reappear after data/index units begin.
            if matches!(unit, TableUnit::Metadata(_)) {
                return Err(invalid());
            }
        }
    }
    if let TableUnit::ValueIndex {
        name,
        document: Some(_),
    } = unit
    {
        if !matches!(previous_unit, Some(TableUnit::ValueIndex { name: before, .. }) if **before == **name)
        {
            return Err(invalid());
        }
    }
    Ok(())
}

fn invalid() -> BackupError {
    BackupError::Invalid("incomplete or unordered memory image membership")
}
