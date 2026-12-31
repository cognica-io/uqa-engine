//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Logical page estimates for heap scans and B-tree bulk builds. The physical store owns its own page and I/O accounting.

use super::ColumnStatistics;
use uqa_sql::{
    ast::{ColumnDef, GeneratedColumnKind},
    schema::indexes::options::BTreeFillFactor,
    ColumnType, SQLError,
};

const UNKNOWN_WIDTH: u64 = 32;

/// Combine measured attributes with typed computations in their actual output order.
pub(crate) fn projected_width<'a>(
    targets: impl Iterator<Item = (Option<u64>, Option<&'a ColumnType>)>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<u64, SQLError> {
    let mut bytes = 0_u64;
    for (measured, ty) in targets {
        control.check()?;
        let width = measured.unwrap_or_else(|| ty.map_or(UNKNOWN_WIDTH, type_width));
        bytes = bytes
            .checked_add(width)
            .ok_or_else(|| SQLError::Internal("EXPLAIN estimated row width overflow".into()))?;
    }
    Ok(bytes)
}

/// Use the SQL physical width where fixed, then declared bounds or the conventional variable-width estimate. These are plan estimates, never measured Rust allocations.
pub(crate) fn type_width(ty: &ColumnType) -> u64 {
    let ty = uqa_sql::catalog::domain::underlying_type(ty);
    if matches!(ty, ColumnType::Named(_)) {
        return UNKNOWN_WIDTH;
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
        _ => return UNKNOWN_WIDTH,
    };
    if maximum <= UNKNOWN_WIDTH {
        maximum
    } else {
        UNKNOWN_WIDTH + (maximum.min(1000) - UNKNOWN_WIDTH) / 2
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
const BTREE_SPACE: u64 = BLOCK - PAGE_HEADER - BTREE_OPAQUE;
const HEAP_SPACE: u64 = BLOCK - PAGE_HEADER;
const ALIGNED_HEAP_HEADER: u64 = 24;

/// The last occupied logical page can accept more versions. Tuples on older
/// pages still occupy space after a wider replacement has been inserted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapLayout {
    pub pages: u32,
    pub tail_free: u32,
}

impl HeapLayout {
    /// Project the fraction covered by the storage visibility scan onto
    /// the logical page count used for costing and pg_class.
    pub fn visible_pages(self, scanned: u32, visible: u32) -> u32 {
        if scanned == 0 {
            return 0;
        }
        let scaled = u64::from(self.pages) * u64::from(visible.min(scanned)) / u64::from(scanned);
        u32::try_from(scaled).expect("visible pages cannot exceed the logical page count")
    }

    /// Estimate the newly written versions with the current local sample. The
    /// earlier population retains the page density measured at its publication.
    pub fn sample(
        columns: &[ColumnDef],
        statistics: &ColumnStatistics,
        live: u64,
        growth: Option<(u32, u32, u64)>,
    ) -> Result<Self, SQLError> {
        let width = heap_item_space(columns, Some(statistics));
        let per_page = HEAP_SPACE / width;
        let (pages, free, written) = growth.unwrap_or((0, 0, live));
        let free = u64::from(free);
        if free > HEAP_SPACE || (pages == 0 && free > 0) {
            return Err(SQLError::Internal(
                "invalid free space in heap statistics".into(),
            ));
        }
        let used = written.min(free / width);
        let additional = written - used;
        let allocated = u64::from(pages).saturating_add(additional.div_ceil(per_page));
        let required = live.div_ceil(per_page);
        let tail_free = if required > allocated {
            free_on_last_page(live, width, per_page)
        } else if additional != 0 {
            free_on_last_page(additional, width, per_page)
        } else {
            free - used * width
        };
        Ok(Self {
            pages: u32::try_from(allocated.max(required)).map_err(|_| {
                SQLError::Internal("heap page estimate exceeds the relation block range".into())
            })?,
            tail_free: u32::try_from(tail_free)
                .map_err(|_| SQLError::Internal("heap free space exceeds the page size".into()))?,
        })
    }
}

fn free_on_last_page(rows: u64, width: u64, per_page: u64) -> u64 {
    HEAP_SPACE - ((rows - 1) % per_page + 1) * width
}

fn stored_column(column: &ColumnDef) -> bool {
    !column
        .generated
        .as_ref()
        .is_some_and(|generated| generated.kind == GeneratedColumnKind::Virtual)
}

fn heap_item_space(columns: &[ColumnDef], statistics: Option<&ColumnStatistics>) -> u64 {
    let mut offset = ALIGNED_HEAP_HEADER;
    for column in columns {
        if !stored_column(column) {
            continue;
        }
        let width = column_width(column, statistics);
        if !uqa_sql::catalog::pg_uses_short_header(&column.ty, width) {
            offset = offset.next_multiple_of(alignment(column));
        }
        offset = offset.saturating_add(width);
        if offset >= HEAP_SPACE {
            return HEAP_SPACE;
        }
    }
    (offset.next_multiple_of(ALIGNMENT) + ITEM_ID).min(HEAP_SPACE)
}

/// Page and row estimates for costing a heap scan, in PostgreSQL logical units.
#[derive(Clone, Copy, Debug)]
pub struct HeapEstimate {
    pub(crate) pages: u64,
    pub(crate) rows: u64,
    pub(crate) sampled: bool,
    pub(crate) visible_fraction: f64,
    pub(crate) index_pages: u32,
    pub(crate) index_levels: u32,
}

impl super::HeapColumns {
    pub(crate) fn estimate(
        &self,
        current: u64,
        key: Option<&str>,
    ) -> Result<HeapEstimate, SQLError> {
        let fallback = key.filter(|_| self.index.is_none());
        let mut estimate = HeapEstimate::from_scan(
            &self.columns,
            current,
            self.measured,
            fallback,
            &self.statistics,
        )?;
        if let Some(index) = &self.index {
            let mut size = index.sample;
            if let Some(column) = key
                .filter(|_| self.measured.is_none_or(|heap| current > heap.rows))
                .and_then(|field| self.columns.iter().find(|column| column.name == field))
            {
                let datum = index
                    .average_width
                    .unwrap_or_else(|| column_width(column, Some(&self.statistics)));
                let width = index_item_end(TUPLE_HEADER, column, datum).next_multiple_of(ALIGNMENT);
                let retired = index.writes.saturating_sub(current).max(size.excluded);
                size = size.grown(current, retired, width, index.fill)?;
            }
            estimate.index_pages = size.pages;
            estimate.index_levels = size.levels;
        }
        Ok(estimate)
    }
}

impl HeapEstimate {
    /// Reuse a measured population when available. For a new relation, `table_block_relation_estimate_size` uses at least ten pages and the declared column widths.
    pub fn from_columns(
        columns: &[ColumnDef],
        current: u64,
        measured: Option<(u64, u32)>,
        field: &str,
    ) -> Result<Self, SQLError> {
        Self::from_statistics(
            columns,
            current,
            measured,
            field,
            &ColumnStatistics::default(),
        )
    }

    /// Use the physical table's local distributions, including a parent's local sample when it also has inheritance statistics.
    pub fn from_statistics(
        columns: &[ColumnDef],
        current: u64,
        measured: Option<(u64, u32)>,
        field: &str,
        statistics: &ColumnStatistics,
    ) -> Result<Self, SQLError> {
        Self::from_scan(
            columns,
            current,
            measured.map(|(rows, pages)| super::HeapSample {
                rows,
                pages,
                visible: 0,
            }),
            Some(field),
            statistics,
        )
    }

    /// Scale the measured all-visible fraction by relation growth. Only the
    /// scanned population can avoid heap visits during an index-only read.
    pub fn from_scan(
        columns: &[ColumnDef],
        current: u64,
        measured: Option<super::HeapSample>,
        key: Option<&str>,
        statistics: &ColumnStatistics,
    ) -> Result<Self, SQLError> {
        const MIN_UNSAMPLED_PAGES: u64 = 10;
        let sample = measured.filter(|sample| sample.pages > 0);
        let widths = sample.map(|_| statistics);
        let declared = || {
            columns
                .iter()
                .filter(|column| stored_column(column))
                .fold(0u64, |width, column| {
                    width.saturating_add(column_width(column, None))
                })
        };
        let capacity = |width: u64| {
            HEAP_SPACE
                / (ALIGNED_HEAP_HEADER + ITEM_ID)
                    .saturating_add(width)
                    .min(HEAP_SPACE)
        };
        let per_page = match widths {
            Some(_) => HEAP_SPACE / heap_item_space(columns, widths),
            None => capacity(declared().saturating_add(ALIGNMENT - 1) / ALIGNMENT * ALIGNMENT),
        };
        let current_pages = current.div_ceil(per_page);
        let (index_pages, index_levels) = if let Some(column) =
            key.and_then(|field| columns.iter().find(|column| column.name == field))
        {
            btree_layout(
                current,
                std::slice::from_ref(column),
                1,
                BTreeFillFactor::default(),
                widths,
            )?
        } else {
            (1, 1)
        };
        if let Some(sample) = sample {
            let rows = sample.rows;
            let original = u64::from(sample.pages).max(rows.div_ceil(per_page));
            let pages = original.max(current_pages);
            let estimate = (rows as f64 / original as f64 * pages as f64).round_ties_even();
            return Ok(Self {
                pages,
                rows: estimate as u64,
                sampled: true,
                visible_fraction: f64::from(sample.visible.min(sample.pages))
                    / f64::from(sample.pages)
                    * (original as f64 / pages as f64),
                index_pages,
                index_levels,
            });
        }
        let pages = current_pages.max(MIN_UNSAMPLED_PAGES);
        Ok(Self {
            pages,
            rows: pages.saturating_mul(capacity(declared())),
            sampled: false,
            visible_fraction: 0.0,
            index_pages,
            index_levels,
        })
    }
}

fn column_width(column: &ColumnDef, statistics: Option<&ColumnStatistics>) -> u64 {
    statistics
        .and_then(|stats| stats.local_average_width(&column.name))
        .unwrap_or_else(|| type_width(&column.ty))
}

fn alignment(column: &ColumnDef) -> u64 {
    match uqa_sql::catalog::type_metadata::pg_type_align(&column.ty) {
        "d" => ALIGNMENT,
        "i" => 4,
        "s" => 2,
        _ => 1,
    }
}

fn index_item_end(offset: u64, column: &ColumnDef, width: u64) -> u64 {
    offset
        .next_multiple_of(alignment(column))
        .saturating_add(width)
        .min(BTREE_SPACE)
}

fn tuple_width(columns: &[ColumnDef], statistics: Option<&ColumnStatistics>) -> u64 {
    let bytes = columns.iter().fold(TUPLE_HEADER, |offset, column| {
        index_item_end(offset, column, column_width(column, statistics))
    });
    bytes.next_multiple_of(ALIGNMENT)
}

fn bulk_pages(items: u64, width: u64, leaf: bool, fill: u8) -> u64 {
    // Leave one line pointer for the high key and one for the incoming tuple.
    let mut available = BTREE_SPACE - 2 * ITEM_ID;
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
    Ok(btree_layout(rows, columns, keys, fill, None)?.0)
}

fn btree_layout(
    rows: u64,
    columns: &[ColumnDef],
    keys: usize,
    fill: BTreeFillFactor,
    statistics: Option<&ColumnStatistics>,
) -> Result<(u32, u32), SQLError> {
    if rows == 0 {
        return Ok((1, 1));
    }
    let leaves = bulk_pages(rows, tuple_width(columns, statistics), true, fill.percent());
    let separator = tuple_width(
        columns
            .get(..keys)
            .ok_or_else(|| SQLError::Internal("index key count exceeds attribute count".into()))?,
        statistics,
    );
    branch_layout(leaves, separator, bulk_pages)
}

/// Each root-to-leaf path includes the leaf. The metapage is counted only in the relation size.
fn branch_layout(
    mut level: u64,
    separator: u64,
    level_pages: fn(u64, u64, bool, u8) -> u64,
) -> Result<(u32, u32), SQLError> {
    let mut levels = 0;
    let mut pages = 1u64;
    loop {
        levels += 1;
        pages = pages.checked_add(level).ok_or_else(page_overflow)?;
        if level == 1 {
            break;
        }
        level = level_pages(level, separator, false, BRANCH_FILL);
    }
    Ok((u32::try_from(pages).map_err(|_| page_overflow())?, levels))
}

/// Published logical size of one physical index. Rebuilding the index starts
/// a new population and omits heap versions already retired at build time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BTreeSample {
    pub pages: u32,
    pub levels: u32,
    pub excluded: u64,
}

impl BTreeSample {
    /// One unfiltered key with no payload. Width comes from the same local
    /// population as the heap. VACUUM frees space without rebuilding the tree.
    pub fn sample(
        key: &ColumnDef,
        fill: BTreeFillFactor,
        statistics: &ColumnStatistics,
        live: u64,
        retired: u64,
        previous: Option<Self>,
    ) -> Result<Self, SQLError> {
        let columns = std::slice::from_ref(key);
        // Building a sorted tree reserves space on every leaf. Inserting
        // into an existing one can use that space up to the split point.
        let Some(previous) = previous else {
            let (pages, levels) = btree_layout(live, columns, 1, fill, Some(statistics))?;
            return Ok(Self {
                pages,
                levels,
                excluded: retired,
            });
        };
        previous.grown(live, retired, tuple_width(columns, Some(statistics)), fill)
    }

    fn grown(
        self,
        live: u64,
        retired: u64,
        width: u64,
        fill: BTreeFillFactor,
    ) -> Result<Self, SQLError> {
        let excluded = self.excluded.min(retired);
        let (pages, levels) = if live == 0 && retired == excluded {
            (self.pages, self.levels)
        } else {
            let leaves = split_leaves(live, retired - excluded, width, fill)?;
            let (allocated, depth) = branch_layout(leaves, width, insertion_pages)?;
            (self.pages.max(allocated), self.levels.max(depth))
        };
        Ok(Self {
            pages,
            levels,
            excluded,
        })
    }
}

/// An ordered stream can fill the rightmost page before the first split.
/// Each subsequent split leaves a high key on the left and moves a suffix
/// to the right. For equal-width entries the weighted free-space difference
/// in `PostgreSQL`'s `nbtsplitloc.c` is linear in the number of entries kept.
/// Solve for its nearest split point once per level, independent of row count.
fn insertion_pages(items: u64, width: u64, leaf: bool, fill: u8) -> u64 {
    let slot = width + ITEM_ID;
    // Each branch starts with a downlink without a separator key.
    let discount = if leaf { 0 } else { width - TUPLE_HEADER };
    let space = BTREE_SPACE + discount;
    let capacity = space / slot;
    if items <= capacity {
        return 1;
    }
    // Keep the branch fanout at least two for oversized width estimates.
    if capacity < 2 {
        return if leaf { items } else { items.div_ceil(2) };
    }
    // The prospective leaf high key reserves room for a heap identifier.
    let high = slot + if leaf { ALIGNMENT } else { 0 };
    let excess = slot - space % slot;
    let weight = u64::from(fill);
    let balance = weight * (space - high) + (100 - weight) * excess;
    let left = balance.saturating_sub((100 - weight) * discount);
    let stride = ((left + 50 * slot) / (100 * slot)).max(1);
    1 + (items - capacity).div_ceil(stride)
}

/// Estimate space for old and replacement entries on a leaf. A posting
/// tuple stores the two item pointers after the aligned key. Unpaired old
/// entries keep their own line pointers. A right-edge split leaves the
/// fill target on the left and reserves the right sibling for growth.
fn split_leaves(
    live: u64,
    retired: u64,
    width: u64,
    fill: BTreeFillFactor,
) -> Result<u64, SQLError> {
    const PAIR: u64 =
        (2 * size_of::<uqa_core::TupleIdentifierBytes>() as u64).next_multiple_of(ALIGNMENT);
    if retired == 0 {
        return Ok(insertion_pages(live, width, true, fill.percent()));
    }
    let paired = live.min(retired);
    let bytes = live
        .max(retired)
        .checked_mul(width + ITEM_ID)
        .and_then(|keys| keys.checked_add(paired.checked_mul(PAIR)?))
        .ok_or_else(page_overflow)?;
    if bytes <= BTREE_SPACE {
        return Ok(1);
    }
    let left =
        bytes / 100 * u64::from(fill.percent()) + bytes % 100 * u64::from(fill.percent()) / 100;
    Ok(left.div_ceil(BTREE_SPACE) + (bytes - left).div_ceil(BTREE_SPACE))
}

fn page_overflow() -> SQLError {
    SQLError::Internal("B-tree page estimate exceeds the relation block range".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_and_index_costs_use_the_local_sample_for_each_physical_attribute() {
        use super::super::ColumnStats;
        let columns = ["id", "route"].map(|name| ColumnDef::nullable(name, ColumnType::Text));

        let narrow = ColumnStats {
            avg_width: Some(4),
            row_count: 256,
            ..ColumnStats::default()
        };

        let mut parent = ColumnStats {
            avg_width: Some(163),
            row_count: 512,
            inherited: Some(true),
            local_stats: Some(Box::new(narrow.clone())),
            ..ColumnStats::default()
        };
        let distributions = |route| {
            super::super::RelationStats::new(256)
                .with_column("id", narrow.clone())
                .with_column("route", route)
                .columns
        };
        let stats = distributions(parent.clone());
        let estimate = |sample, stats: &ColumnStatistics| {
            HeapEstimate::from_statistics(&columns, 256, sample, "id", stats).unwrap()
        };
        let measured = Some((256, 1));
        let local = estimate(measured, &stats);
        assert_eq!((local.pages, local.rows, local.index_pages), (2, 256, 2));
        assert_eq!(estimate(Some((256, 5)), &stats).pages, 5);
        parent.local_stats = None;
        let stats = distributions(parent.clone());
        assert_eq!(estimate(measured, &stats).pages, 3);
        parent.inherited = Some(false);
        let stats = distributions(parent);
        let wide = estimate(measured, &stats);
        assert_eq!((wide.pages, wide.rows, wide.index_pages), (7, 256, 2));
        let unsampled = estimate(None, &stats);
        let declared = HeapEstimate::from_columns(&columns, 256, None, "id").unwrap();
        assert_eq!(
            (unsampled.pages, unsampled.rows, unsampled.index_pages),
            (declared.pages, declared.rows, declared.index_pages)
        );
    }

    #[test]
    fn heap_measurement_keeps_the_density_at_each_publication() {
        let columns = ["id", "route"].map(|name| ColumnDef::nullable(name, ColumnType::Text));
        let sample = |rows, id, route, growth| {
            let stats = columns
                .iter()
                .zip([id, route])
                .map(|(column, width)| {
                    (
                        column.name.clone(),
                        super::super::ColumnStats {
                            avg_width: Some(width),
                            row_count: rows,
                            ..Default::default()
                        },
                    )
                })
                .collect();
            HeapLayout::sample(&columns, &stats, rows, growth).unwrap()
        };
        for (rows, key, width, writes, before, after) in
            [(96, 3, 597, 95, 1, 9), (256, 4, 163, 255, 2, 8)]
        {
            let initial = sample(rows, key, key, None);
            assert_eq!(initial.pages, before);
            let wide = sample(
                rows,
                key,
                width,
                Some((initial.pages, initial.tail_free, writes)),
            );
            assert_eq!(wide.pages, after);
            assert_eq!(
                sample(rows, key, width, Some((wide.pages, wide.tail_free, 0))),
                wide
            );
            assert_eq!(
                sample(rows - 1, key, width, Some((wide.pages, wide.tail_free, 0))),
                wide
            );
        }
        let empty = sample(0, 3, 3, None);
        assert_eq!((empty.pages, empty.tail_free), (0, 0));
        assert_eq!(sample(1, 3, 3, Some((0, 0, 1))).pages, 1);
    }

    #[test]
    fn retained_entries_split_a_leaf_until_the_physical_index_is_rebuilt() {
        let column = ColumnDef::nullable("key", ColumnType::Text);
        let stats = [(
            column.name.clone(),
            super::super::ColumnStats {
                avg_width: Some(4),
                ..Default::default()
            },
        )]
        .into_iter()
        .collect();
        let empty =
            BTreeSample::sample(&column, BTreeFillFactor::default(), &stats, 0, 0, None).unwrap();
        for (rows, inserted, expected, rebuilt_pages) in [
            (96, 2, 2, 2),
            (224, 2, 2, 2),
            (240, 2, 4, 2),
            (248, 2, 4, 2),
            (256, 2, 5, 2),
            (384, 2, 5, 4),
            (407, 2, 5, 4),
            (408, 4, 5, 4),
            (430, 4, 5, 4),
        ] {
            let measure = |dead, prior| {
                BTreeSample::sample(
                    &column,
                    BTreeFillFactor::default(),
                    &stats,
                    rows,
                    dead,
                    prior,
                )
                .unwrap()
            };
            let created = measure(0, Some(empty));
            assert_eq!(created.pages, inserted);
            let updated = measure(rows - 1, Some(created));
            assert_eq!(
                (updated.pages, updated.levels),
                (expected, if expected > 2 { 2 } else { 1 })
            );
            assert_eq!(measure(0, Some(updated)), updated);
            let rebuilt = measure(rows - 1, None);
            assert_eq!(rebuilt.pages, rebuilt_pages);
            assert_eq!(measure(rows - 1, Some(rebuilt)), rebuilt);
            assert_eq!(measure(0, Some(rebuilt)), measure(0, None));
        }
    }

    #[test]
    fn ordered_insertions_split_the_right_edge_at_each_level() {
        // PostgreSQL 18.4 pg_relation_size after inserting ascending distinct
        // text keys of 5, 85 and 125 bytes into empty primary indexes.
        for (bytes, fill, first, second, pages) in [
            (5, 90, 408, 774, 13),
            (5, 50, 408, 611, 21),
            (5, 75, 408, 713, 15),
            (85, 90, 82, 154, 58),
            (85, 50, 82, 122, 103),
            (85, 75, 82, 142, 69),
            (125, 90, 59, 111, 81),
            (125, 50, 59, 88, 142),
            (125, 75, 59, 102, 97),
        ] {
            let key = ColumnDef::nullable("id", ColumnType::Text);
            let stats = [(
                key.name.clone(),
                super::super::ColumnStats {
                    avg_width: Some(bytes + 1),
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect();
            let fill =
                BTreeFillFactor::from_options(&[("fillfactor".into(), fill.to_string())]).unwrap();
            let mut prior = None;
            for (rows, expected) in [
                (0, 1),
                (first - 1, 2),
                (first, 4),
                (second - 1, 4),
                (second, 5),
                (4000, pages),
            ] {
                let size = BTreeSample::sample(&key, fill, &stats, rows, 0, prior).unwrap();
                assert_eq!(size.pages, expected, "key {bytes}, {fill:?}, rows {rows}");
                prior = Some(size);
            }
        }
    }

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
