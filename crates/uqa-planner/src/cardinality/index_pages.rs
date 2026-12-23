//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Logical page estimates for heap scans and B-tree bulk builds. The physical store owns its own page and I/O accounting.

use uqa_sql::{ast::ColumnDef, schema::indexes::options::BTreeFillFactor, ColumnType, SQLError};

/// Use the SQL physical width where fixed, then declared bounds or the conventional variable-width estimate. These are plan estimates, never measured Rust allocations.
pub(crate) fn type_width(ty: &ColumnType) -> u64 {
    if let ColumnType::Domain { base, .. } = ty {
        return type_width(base);
    }
    if matches!(ty, ColumnType::Named(_)) {
        return 32;
    }
    let fixed = uqa_sql::catalog::type_metadata::pg_type_len(ty);
    if fixed > 0 {
        return fixed as u64;
    }
    let maximum = match ty {
        ColumnType::Character(characters) => return u64::from(*characters) * 4 + 4,
        ColumnType::Varchar(Some(characters)) => u64::from(*characters) * 4 + 4,
        ColumnType::Bit(Some(bits)) | ColumnType::VarBit(Some(bits)) => {
            u64::from(*bits).div_ceil(8) + 8
        }
        ColumnType::Numeric {
            precision: Some(precision),
            ..
        } => (u64::from(*precision) + 6) / 4 * 2 + 8,
        ColumnType::Vector(dimensions) => return u64::from(*dimensions) * 4,
        _ => return 32,
    };
    if maximum <= 32 {
        maximum
    } else {
        32 + (maximum.min(1000) - 32) / 2
    }
}

// PostgreSQL page layout, nbtree.h and the bulk load thresholds in nbtsort.c.
const BLOCK: u64 = 8 * 1024;
const PAGE_HEADER: u64 = 24;
const BTREE_OPAQUE: u64 = 16;
const ITEM_ID: u64 = 4;
const ALIGNMENT: u64 = 8;
const TUPLE_HEADER: u64 = 8;
const BRANCH_FILL: u8 = 70;

/// Page and row estimates for costing a heap scan, in PostgreSQL logical units.
#[derive(Clone, Copy, Debug)]
pub struct HeapEstimate {
    pub(crate) pages: u64,
    pub(crate) rows: u64,
    pub(crate) sampled: bool,
    pub(crate) index_pages: u32,
    pub(crate) index_levels: u32,
}

impl HeapEstimate {
    /// Reuse a measured population when available. For a new relation, `table_block_relation_estimate_size` uses at least ten pages and the declared column widths.
    pub fn from_columns(
        columns: &[ColumnDef],
        current: u64,
        measured: Option<(u64, u32)>,
        field: &str,
    ) -> Result<Self, SQLError> {
        const MIN_UNSAMPLED_PAGES: u64 = 10;
        const ALIGNED_HEAP_HEADER: u64 = 24;
        // PostgreSQL scales the last measured tuple density to the current
        // heap. UQA's tuple addresses use logical slots, so both page counts
        // use the declared layout for the corresponding population.
        let payload = columns.iter().fold(0u64, |width, column| {
            width.saturating_add(type_width(&column.ty))
        });
        let capacity =
            |width: u64| ((BLOCK - PAGE_HEADER) / (ALIGNED_HEAP_HEADER + ITEM_ID + width)).max(1);
        let per_page = capacity(payload.next_multiple_of(ALIGNMENT));
        let current_pages = current.div_ceil(per_page);
        let (index_pages, index_levels) =
            if let Some(column) = columns.iter().find(|column| column.name == field) {
                btree_layout(
                    current,
                    std::slice::from_ref(column),
                    1,
                    BTreeFillFactor::default(),
                )?
            } else {
                (1, 1)
            };
        if let Some((rows, pages)) = measured.filter(|(_, pages)| *pages > 0) {
            let original = u64::from(pages).max(rows.div_ceil(per_page));
            let pages = original.max(current_pages);
            let estimate = (rows as f64 / original as f64 * pages as f64).round_ties_even();
            return Ok(Self {
                pages,
                rows: estimate as u64,
                sampled: true,
                index_pages,
                index_levels,
            });
        }
        let pages = current_pages.max(MIN_UNSAMPLED_PAGES);
        Ok(Self {
            pages,
            rows: pages.saturating_mul(capacity(payload)),
            sampled: false,
            index_pages,
            index_levels,
        })
    }
}

fn tuple_width(columns: &[ColumnDef]) -> u64 {
    let bytes = columns.iter().fold(TUPLE_HEADER, |offset, column| {
        let alignment = match uqa_sql::catalog::type_metadata::pg_type_align(&column.ty) {
            "d" => ALIGNMENT,
            "i" => 4,
            "s" => 2,
            _ => 1,
        };
        offset.next_multiple_of(alignment) + type_width(&column.ty)
    });
    bytes.next_multiple_of(ALIGNMENT)
}

fn level_pages(items: u64, width: u64, leaf: bool, fill: u8) -> u64 {
    // Leave one line pointer for the high key and one for the incoming tuple.
    let mut available = BLOCK - PAGE_HEADER - BTREE_OPAQUE - 2 * ITEM_ID;
    if !leaf {
        // The first downlink has no key.
        available += width - TUPLE_HEADER;
    }
    let reserve = BLOCK * (100 - u64::from(fill)) / 100;
    let required = width + if leaf { ALIGNMENT } else { 0 };
    let slots = available.saturating_sub(reserve.max(required)) / (width + ITEM_ID) + 1;
    // Each split moves the last item to the new page. Each non-root internal page must make progress on its child set.
    let stride = slots.saturating_sub(1).max(2);
    items.saturating_sub(1).div_ceil(stride).max(1)
}

/// Compute logical pages from the declared key and payload types and the last measured population. Upper levels carry separator keys only. Widths are estimates for variable-length values and the model assumes uncompressed, distinct keys.
pub fn btree_pages(
    rows: u64,
    columns: &[ColumnDef],
    keys: usize,
    fill: BTreeFillFactor,
) -> Result<u32, SQLError> {
    Ok(btree_layout(rows, columns, keys, fill)?.0)
}

fn btree_layout(
    rows: u64,
    columns: &[ColumnDef],
    keys: usize,
    fill: BTreeFillFactor,
) -> Result<(u32, u32), SQLError> {
    let mut levels = 0;
    let mut pages = 1u64; // metapage
    if rows > 0 {
        let mut level = level_pages(rows, tuple_width(columns), true, fill.percent());
        let separator =
            tuple_width(columns.get(..keys).ok_or_else(|| {
                SQLError::Internal("index key count exceeds attribute count".into())
            })?);
        loop {
            levels += 1;
            pages = pages.checked_add(level).ok_or_else(page_overflow)?;
            if level == 1 {
                break;
            }
            level = level_pages(level, separator, false, BRANCH_FILL);
        }
    }
    Ok((
        u32::try_from(pages).map_err(|_| page_overflow())?,
        levels.max(1),
    ))
}

fn page_overflow() -> SQLError {
    SQLError::Internal("B-tree page estimate exceeds the relation block range".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_index_page_boundaries_match_postgresql_18_bulk_builds() {
        let key = [ColumnDef::nullable("k", ColumnType::Integer)];
        let half = BTreeFillFactor::from_parameters(r#"{"fillfactor":"50"}"#).unwrap();
        let default = BTreeFillFactor::default();
        for (fill, rows, expected) in [
            (default, 0, 1),
            (default, 1, 2),
            (default, 367, 2),
            (default, 368, 4),
            (default, 734, 5),
            (half, 203, 2),
            (half, 204, 4),
        ] {
            assert_eq!(btree_pages(rows, &key, 1, fill).unwrap(), expected);
        }
    }
}
