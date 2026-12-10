//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Structural component ordering for extensible memory images; logical slot completeness remains with the engine owner.

use super::{BackupError, BackupResult, DecodedMemoryImageAddress as Address, UnitKind};
use crate::backup::{DecodedMemoryTableUnit as TableUnit, MEMORY_IMAGE_RESOURCE_KINDS};

pub(super) fn end(previous: Option<&Address>) -> BackupResult<()> {
    match previous {
        None => Err(invalid()),
        Some(_) => Ok(()),
    }
}

pub(super) fn next(
    previous: Option<&Address>,
    current: &Address,
    kind: UnitKind,
) -> BackupResult<()> {
    // At least one catalog unit must precede resources and tables; slots are strictly increasing and nonzero.
    if let Address::Catalog(slot) = current {
        if *slot == 0 || kind != UnitKind::Metadata {
            return Err(invalid());
        }
        return match previous {
            None => Ok(()),
            Some(Address::Catalog(before)) if *slot > *before => Ok(()),
            _ => Err(invalid()),
        };
    }
    // Any non-catalog section requires at least one preceding catalog unit.
    if previous.is_none() {
        return Err(invalid());
    }
    let expected_kind = match current {
        Address::LargeObjectPage { .. } | Address::MultiXact(_) => UnitKind::Record,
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
            | TableUnit::TupleMark(_)
            | TableUnit::TupleRetirement(_)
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
        return end(previous);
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
            end(previous)?;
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
                return if *slot > *before_slot {
                    Ok(())
                } else {
                    Err(invalid())
                };
            }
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
