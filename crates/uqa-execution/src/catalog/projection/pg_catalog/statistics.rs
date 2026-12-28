//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `pg_statistic` and `pg_stats` projections over transactional column statistics.

use super::super::helpers::{
    oids::split_schema_name,
    rows::{bool_value, catalog_array, column_ordinal, int_value, row, str_value},
    type_metadata::{pg_type_collation_oid, pg_type_len, pg_type_oid},
};
use super::table_relation_oid_from;
use crate::catalog::{
    context::CatalogContext, services::CatalogColumnStatistic, CatalogReadView,
    RelationNameResolution,
};
use std::collections::HashMap;
use uqa_core::Value;
use uqa_sql::{
    ast::{ColumnDef, ColumnType},
    catalog::security::table::{role_has_column_privilege, TableACLPrivilege},
    ResultRow, SQLError,
};

const STATISTIC_KIND_MCV: i64 = 1;
const STATISTIC_KIND_HISTOGRAM: i64 = 2;
const STATISTIC_KIND_CORRELATION: i64 = 3;
const STATISTIC_KIND_MCELEM: i64 = 4;
const STATISTIC_KIND_DECHIST: i64 = 5;
const STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM: i64 = 6;
const STATISTIC_KIND_BOUNDS_HISTOGRAM: i64 = 7;
const NUM_STATISTIC_SLOTS: usize = 5;

struct StatisticSlot {
    kind: i64,
    operator: i64,
    collation: i64,
    numbers: Value,
    values: Value,
}

impl StatisticSlot {
    fn empty() -> Self {
        Self {
            kind: 0,
            operator: 0,
            collation: 0,
            numbers: Value::Null,
            values: Value::Null,
        }
    }
}

struct ProjectedColumnStatistic {
    schema: String,
    table: String,
    attname: String,
    relid: i64,
    attnum: i64,
    inherited: bool,
    null_frac: f64,
    avg_width: i64,
    n_distinct: f64,
    slots: [StatisticSlot; NUM_STATISTIC_SLOTS],
}

pub(in crate::catalog::projection) fn build_pg_statistic(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<Vec<ResultRow>, SQLError> {
    let entries = collect_table_statistics(context, catalog, resolution, false)?;
    Ok(entries
        .into_iter()
        .map(|entry| row(statistic_fields(entry)))
        .collect())
}

fn statistic_fields(
    entry: ProjectedColumnStatistic,
) -> impl IntoIterator<Item = (&'static str, Value)> {
    let [s0, s1, s2, s3, s4] = entry.slots;
    [
        ("starelid", int_value(entry.relid)),
        ("staattnum", int_value(entry.attnum)),
        ("stainherit", bool_value(entry.inherited)),
        ("stanullfrac", Value::Float(entry.null_frac)),
        ("stawidth", int_value(entry.avg_width)),
        ("stadistinct", Value::Float(entry.n_distinct)),
        ("stakind1", int_value(s0.kind)),
        ("stakind2", int_value(s1.kind)),
        ("stakind3", int_value(s2.kind)),
        ("stakind4", int_value(s3.kind)),
        ("stakind5", int_value(s4.kind)),
        ("staop1", int_value(s0.operator)),
        ("staop2", int_value(s1.operator)),
        ("staop3", int_value(s2.operator)),
        ("staop4", int_value(s3.operator)),
        ("staop5", int_value(s4.operator)),
        ("stacoll1", int_value(s0.collation)),
        ("stacoll2", int_value(s1.collation)),
        ("stacoll3", int_value(s2.collation)),
        ("stacoll4", int_value(s3.collation)),
        ("stacoll5", int_value(s4.collation)),
        ("stanumbers1", s0.numbers),
        ("stanumbers2", s1.numbers),
        ("stanumbers3", s2.numbers),
        ("stanumbers4", s3.numbers),
        ("stanumbers5", s4.numbers),
        ("stavalues1", s0.values),
        ("stavalues2", s1.values),
        ("stavalues3", s2.values),
        ("stavalues4", s3.values),
        ("stavalues5", s4.values),
    ]
}

/// Expression statistics have a `pg_statistic` row layout, without an owning
/// attribute. Their identity comes from the surrounding expression array.
pub fn expression_statistic(
    ty: &ColumnType,
    collation: u32,
    statistic: &CatalogColumnStatistic,
) -> Result<Value, SQLError> {
    use uqa_sql::catalog::statistics::StatisticsSample;
    let mut column = ColumnDef::nullable(&statistic.column_name, ty.clone());
    column.collation_oid = Some(collation);
    let entry = project_column_statistic("", "", 0, 0, false, &column, statistic)?;
    Ok(Value::Record(uqa_core::RecordValue::from_parts(
        statistic_fields(entry)
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
        Some(StatisticsSample::expression_type_oid()),
    )))
}

pub(in crate::catalog::projection) fn build_pg_stats(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<Vec<ResultRow>, SQLError> {
    let entries = collect_table_statistics(context, catalog, resolution, true)?;
    Ok(entries
        .into_iter()
        .map(|entry| {
            let mut result = row([
                ("schemaname", str_value(entry.schema)),
                ("tablename", str_value(entry.table)),
                ("attname", str_value(entry.attname)),
                ("inherited", bool_value(entry.inherited)),
            ]);
            result.extend(distribution(
                Value::Float(entry.null_frac),
                int_value(entry.avg_width),
                Value::Float(entry.n_distinct),
                &entry.slots,
                true,
            ));
            result
        })
        .collect())
}

fn distribution(
    null_frac: Value,
    width: Value,
    distinct: Value,
    slots: &[StatisticSlot],
    ranges: bool,
) -> ResultRow {
    let slot_values = |kind: i64| {
        slots
            .iter()
            .find(|slot| slot.kind == kind)
            .map_or(Value::Null, |slot| slot.values.clone())
    };
    let slot_numbers = |kind: i64| {
        slots
            .iter()
            .find(|slot| slot.kind == kind)
            .map_or(Value::Null, |slot| slot.numbers.clone())
    };
    let slot_first_number = |kind: i64| match slot_numbers(kind) {
        Value::Array(array) => array.elements().first().cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    };

    let mut result = row([
        ("null_frac", null_frac),
        ("avg_width", width),
        ("n_distinct", distinct),
        ("most_common_vals", slot_values(STATISTIC_KIND_MCV)),
        ("most_common_freqs", slot_numbers(STATISTIC_KIND_MCV)),
        ("histogram_bounds", slot_values(STATISTIC_KIND_HISTOGRAM)),
        ("correlation", slot_first_number(STATISTIC_KIND_CORRELATION)),
        ("most_common_elems", slot_values(STATISTIC_KIND_MCELEM)),
        (
            "most_common_elem_freqs",
            slot_numbers(STATISTIC_KIND_MCELEM),
        ),
        ("elem_count_histogram", slot_numbers(STATISTIC_KIND_DECHIST)),
    ]);
    if ranges {
        result.extend(row([
            (
                "range_length_histogram",
                slot_values(STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM),
            ),
            (
                "range_empty_frac",
                slot_first_number(STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM),
            ),
            (
                "range_bounds_histogram",
                slot_values(STATISTIC_KIND_BOUNDS_HISTOGRAM),
            ),
        ]));
    }
    result
}

pub(super) fn expression_distribution(item: Option<&Value>) -> Result<ResultRow, SQLError> {
    let Some(item) = item else {
        return Ok(distribution(
            Value::Null,
            Value::Null,
            Value::Null,
            &[],
            false,
        ));
    };
    let invalid = || SQLError::Internal("invalid pg_statistic expression row".into());
    let Value::Record(record) = item else {
        return Err(invalid());
    };
    let field = |name: &str| {
        record
            .iter()
            .find(|(key, _)| key.as_str() == name)
            .map(|(_, v)| v.clone())
            .ok_or_else(invalid)
    };
    let mut slots = Vec::with_capacity(NUM_STATISTIC_SLOTS);
    for number in 1..=NUM_STATISTIC_SLOTS {
        let Value::Int(kind) = field(&format!("stakind{number}"))? else {
            return Err(invalid());
        };
        slots.push(StatisticSlot {
            kind,
            numbers: field(&format!("stanumbers{number}"))?,
            values: field(&format!("stavalues{number}"))?,
            ..StatisticSlot::empty()
        });
    }
    Ok(distribution(
        field("stanullfrac")?,
        field("stawidth")?,
        field("stadistinct")?,
        &slots,
        false,
    ))
}

fn collect_table_statistics(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    filter_column_select: bool,
) -> Result<Vec<ProjectedColumnStatistic>, SQLError> {
    let definitions = &catalog.snapshot().definitions;
    let mut rows = Vec::new();
    let can_read = |security: Option<&uqa_sql::catalog::security::TableSecurity>, column: &str| {
        security.is_none_or(|security| {
            role_has_column_privilege(
                security,
                column,
                resolution.current_user(),
                TableACLPrivilege::Select,
                &definitions.roles,
                definitions,
            )
        })
    };
    for table_name in catalog.table_names() {
        let stats = context.table_column_statistics(&table_name)?;
        if stats.is_empty() {
            continue;
        }
        let table = catalog
            .table(resolution, &table_name)?
            .ok_or_else(|| SQLError::UnknownTable(table_name.clone()))?;
        let relid = table_relation_oid_from(catalog, resolution, &table_name)?;
        let (schema, name) = split_schema_name(&table_name)?;
        let security = filter_column_select
            .then(|| catalog.relation_security_names(&table.security))
            .transpose()?;
        project_statistics(
            &mut rows,
            &schema,
            &name,
            relid,
            &table.columns,
            &stats,
            |column| can_read(security.as_ref(), column),
        )?;
    }
    for index in super::catalog_index_relations(catalog, resolution)? {
        let Some(binding) = &index.definition.catalog else {
            continue;
        };
        let names = index.definition.attribute_names(&index.columns);
        let stats = context.index_column_statistics(
            &index.table_name,
            &binding.identity.object_id,
            &names,
        )?;
        if stats.is_empty() {
            continue;
        }
        let table = catalog
            .table(resolution, &index.table_name)?
            .ok_or_else(|| SQLError::UnknownTable(index.table_name.clone()))?;
        let columns = index.attributes(&table.columns, table.columns_declared)?;
        let security = filter_column_select
            .then(|| {
                catalog.relation_security_names(
                    &uqa_sql::catalog::security::BoundTableSecurity::owner(
                        table.security.role_owner,
                    ),
                )
            })
            .transpose()?;
        project_statistics(
            &mut rows,
            &index.relation.schema,
            &index.relation.name,
            index.oid(),
            &columns,
            &stats,
            |column| can_read(security.as_ref(), column),
        )?;
    }
    Ok(rows)
}

fn project_statistics(
    rows: &mut Vec<ProjectedColumnStatistic>,
    schema: &str,
    relation: &str,
    relid: i64,
    columns: &[ColumnDef],
    stats: &[CatalogColumnStatistic],
    can_read: impl Fn(&str) -> bool,
) -> Result<(), SQLError> {
    let mut stats_by_column: HashMap<&str, Vec<&CatalogColumnStatistic>> = HashMap::new();
    for stat in stats {
        stats_by_column
            .entry(stat.column_name.as_str())
            .or_default()
            .push(stat);
    }
    for entries in stats_by_column.values_mut() {
        entries.sort_by_key(|stat| stat.inherited);
    }
    for (idx, column) in columns.iter().enumerate() {
        let Some(populations) = stats_by_column.get(column.name.as_str()) else {
            continue;
        };
        if !can_read(&column.name) {
            continue;
        }
        let attnum = column_ordinal(idx, column)?;
        for stat in populations {
            if stat.row_count == 0 {
                continue;
            }
            rows.push(project_column_statistic(
                schema,
                relation,
                relid,
                attnum,
                stat.inherited,
                column,
                stat,
            )?);
        }
    }
    Ok(())
}

fn project_column_statistic(
    schema: &str,
    table: &str,
    relid: i64,
    attnum: i64,
    inherited: bool,
    column: &ColumnDef,
    stat: &CatalogColumnStatistic,
) -> Result<ProjectedColumnStatistic, SQLError> {
    let total_rows = stat.row_count as f64;
    let null_frac = ((stat.null_count as f64 / total_rows).clamp(0.0, 1.0) as f32) as f64;
    let n_distinct = stat.pg_stadistinct.map_or_else(
        || pg_stadistinct(stat.distinct_count, stat.row_count),
        f64::from,
    );
    let avg_width = estimate_column_width(&column.ty, stat);
    let collation = column
        .collation_oid
        .map_or_else(|| pg_type_collation_oid(&column.ty), i64::from);
    let (eq_op, lt_op) = comparison_operators(&column.ty);
    let mut slots = [
        StatisticSlot::empty(),
        StatisticSlot::empty(),
        StatisticSlot::empty(),
        StatisticSlot::empty(),
        StatisticSlot::empty(),
    ];
    // stavalues is declared anyarray. Its physical array header carries the
    // analyzed element identity even for an empty or all-null array.
    let statistic_values = |values| -> Result<Value, SQLError> {
        let element = column.ty.array_element_type().unwrap_or(&column.ty);
        let oid = u32::try_from(pg_type_oid(element))
            .map_err(|_| SQLError::Internal("statistics value type OID overflow".into()))?;
        let Value::Array(array) = catalog_array(values, "pg_statistic.stavalues")? else {
            unreachable!()
        };
        Ok(Value::Array(array.with_element_type_oid(Some(oid))))
    };
    let mut next_slot = 0;

    let (mcv_values, mcv_frequencies) = effective_mcv(stat);
    if !mcv_values.is_empty() && mcv_values.len() == mcv_frequencies.len() {
        if let Ok(values) = statistic_values(mcv_values) {
            let numbers = catalog_array(
                mcv_frequencies
                    .iter()
                    .map(|freq| Value::Float((*freq as f32) as f64))
                    .collect(),
                "pg_statistic.stanumbers",
            )?;
            slots[next_slot] = StatisticSlot {
                kind: STATISTIC_KIND_MCV,
                operator: eq_op,
                collation,
                numbers,
                values,
            };
            next_slot += 1;
        }
    }

    if stat.histogram.len() >= 2 && lt_op != 0 && next_slot < NUM_STATISTIC_SLOTS {
        if let Ok(values) = statistic_values(stat.histogram.clone()) {
            slots[next_slot] = StatisticSlot {
                kind: STATISTIC_KIND_HISTOGRAM,
                operator: lt_op,
                collation,
                numbers: Value::Null,
                values,
            };
        }
    }

    if let Some(correlation) = stat.correlation.filter(|_| lt_op != 0) {
        let slot = slots
            .iter_mut()
            .find(|slot| slot.kind == 0)
            .ok_or_else(|| SQLError::Internal("missing statistic correlation slot".into()))?;
        *slot = StatisticSlot {
            kind: STATISTIC_KIND_CORRELATION,
            operator: lt_op,
            collation,
            numbers: catalog_array(
                vec![Value::Float(f64::from(correlation))],
                "pg_statistic.stanumbers",
            )?,
            values: Value::Null,
        };
    }

    Ok(ProjectedColumnStatistic {
        schema: schema.to_owned(),
        table: table.to_owned(),
        attname: column.name.clone(),
        relid,
        attnum,
        inherited,
        null_frac,
        avg_width,
        n_distinct,
        slots,
    })
}

/// `PostgreSQL` `analyze.c` convention: `0` when all NULL, positive count when `<= 10%` of rows, negative fraction `-(distinct / rows)` otherwise.
fn pg_stadistinct(distinct_count: u64, row_count: u64) -> f64 {
    if distinct_count == 0 || row_count == 0 {
        return 0.0;
    }
    let distinct = distinct_count as f64;
    let rows = row_count as f64;
    let raw = if distinct > 0.1 * rows {
        -(distinct / rows).min(1.0)
    } else {
        distinct
    };
    (raw as f32) as f64
}

fn effective_mcv(stat: &CatalogColumnStatistic) -> (Vec<Value>, Vec<f64>) {
    if !stat.mcv_values.is_empty() && stat.mcv_values.len() == stat.mcv_frequencies.len() {
        return (stat.mcv_values.clone(), stat.mcv_frequencies.clone());
    }
    let non_null = stat.row_count.saturating_sub(stat.null_count);
    if stat.distinct_count == 1 && non_null >= 2 {
        if let Some(value) = stat.min_value.clone() {
            return (vec![value], vec![non_null as f64 / stat.row_count as f64]);
        }
    }
    (Vec::new(), Vec::new())
}

fn estimate_column_width(ty: &ColumnType, stat: &CatalogColumnStatistic) -> i64 {
    let fixed_len = pg_type_len(ty);
    if fixed_len > 0 {
        return fixed_len;
    }
    if stat.null_count >= stat.row_count {
        return 0;
    }
    if let Some(avg_width) = stat.avg_width {
        return i64::from(avg_width);
    }
    let samples = if !stat.mcv_values.is_empty() {
        stat.mcv_values.as_slice()
    } else if !stat.histogram.is_empty() {
        stat.histogram.as_slice()
    } else {
        &[]
    };
    if !samples.is_empty() {
        let total: u64 = samples
            .iter()
            .map(|value| uqa_sql::catalog::pg_typed_value_storage_width(value, ty))
            .sum();
        let average = total / (samples.len() as u64);
        return i64::try_from(average.max(1)).unwrap_or(i64::MAX);
    }
    if let Some(value) = stat.min_value.as_ref().or(stat.max_value.as_ref()) {
        return i64::try_from(uqa_sql::catalog::pg_typed_value_storage_width(value, ty).max(1))
            .unwrap_or(i64::MAX);
    }
    32
}

fn comparison_operators(ty: &ColumnType) -> (i64, i64) {
    let mut current = ty;
    while let ColumnType::Domain { base, .. } = current {
        current = base;
    }
    match current {
        ColumnType::Boolean => (91, 58),
        ColumnType::Bytea => (1955, 1957),
        ColumnType::InternalChar => (92, 631),
        ColumnType::Name => (93, 660),
        ColumnType::BigInteger => (410, 412),
        ColumnType::SmallInteger => (94, 95),
        ColumnType::Integer => (96, 97),
        ColumnType::Text | ColumnType::Varchar(_) => (98, 664),
        ColumnType::Oid
        | ColumnType::Regproc
        | ColumnType::Regprocedure
        | ColumnType::Regoper
        | ColumnType::Regoperator
        | ColumnType::Regclass
        | ColumnType::Regtype
        | ColumnType::Regnamespace
        | ColumnType::Regrole
        | ColumnType::Regcollation
        | ColumnType::Regconfig
        | ColumnType::Regdictionary => (607, 609),
        ColumnType::Real => (620, 622),
        ColumnType::DoublePrecision => (670, 672),
        ColumnType::Bpchar | ColumnType::Character(_) => (1054, 1058),
        ColumnType::Date => (1093, 1095),
        ColumnType::Time | ColumnType::TimePrecision(_) => (1108, 1110),
        ColumnType::Timestamp | ColumnType::TimestampPrecision(_) => (2060, 2062),
        ColumnType::TimestampTz | ColumnType::TimestampTzPrecision(_) => (1320, 1322),
        ColumnType::Interval | ColumnType::IntervalWithFields { .. } => (1330, 1332),
        ColumnType::TimeTz | ColumnType::TimeTzPrecision(_) => (1550, 1552),
        ColumnType::Bit(_) => (1784, 1786),
        ColumnType::VarBit(_) => (1804, 1806),
        ColumnType::Numeric { .. } => (1752, 1754),
        ColumnType::Uuid => (2972, 2974),
        ColumnType::JSONB => (3240, 3242),
        ColumnType::Xid => (352, 0),
        _ => (0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::ArrayValue;

    #[test]
    fn stadistinct_follows_postgresql_ten_percent_threshold() {
        assert_eq!(pg_stadistinct(0, 20), 0.0);
        assert_eq!(pg_stadistinct(1, 20), 1.0);
        assert_eq!(pg_stadistinct(2, 20), 2.0);
        assert_eq!(pg_stadistinct(3, 20), (-0.15_f32) as f64);
        assert_eq!(pg_stadistinct(20, 20), -1.0);
    }

    #[test]
    fn null_columns_use_type_width_and_no_distribution_slots() {
        let all_null = project_column_statistic(
            "public",
            "t",
            20_000,
            1,
            false,
            &ColumnDef::nullable("a", ColumnType::Integer),
            &CatalogColumnStatistic {
                column_name: "a".into(),
                row_count: 5,
                null_count: 5,
                distinct_count: 0,
                ..CatalogColumnStatistic::default()
            },
        )
        .unwrap();
        assert_eq!(all_null.null_frac, 1.0);
        assert_eq!(all_null.avg_width, 4);
        assert_eq!(all_null.n_distinct, 0.0);
        assert_eq!(all_null.slots[0].kind, 0);

        let all_null_text = project_column_statistic(
            "public",
            "t",
            20_000,
            2,
            false,
            &ColumnDef::nullable("b", ColumnType::Text),
            &CatalogColumnStatistic {
                column_name: "b".into(),
                row_count: 5,
                null_count: 5,
                distinct_count: 0,
                ..CatalogColumnStatistic::default()
            },
        )
        .unwrap();
        assert_eq!(all_null_text.avg_width, 0);
    }

    #[test]
    fn constant_columns_have_only_the_most_common_value_slot() {
        let constant = project_column_statistic(
            "public",
            "t",
            20_000,
            1,
            false,
            &ColumnDef::nullable("c", ColumnType::Integer),
            &CatalogColumnStatistic {
                column_name: "c".into(),
                row_count: 20,
                null_count: 0,
                distinct_count: 1,
                avg_width: Some(4),
                inherited: false,
                pg_stadistinct: None,
                correlation: None,
                min_value: Some(Value::Int(42)),
                max_value: Some(Value::Int(42)),
                histogram: Vec::new(),
                mcv_values: vec![Value::Int(42)],
                mcv_frequencies: vec![1.0],
            },
        )
        .unwrap();
        assert_eq!(constant.n_distinct, 1.0);
        assert_eq!(constant.slots[0].kind, STATISTIC_KIND_MCV);
        assert_eq!(constant.slots[0].operator, 96);
        assert_eq!(
            constant.slots[0].values,
            Value::Array(ArrayValue::try_new(vec![Value::Int(42)]).unwrap())
        );
        assert_eq!(constant.slots[1].kind, 0);
    }

    #[test]
    fn correlation_uses_the_ordering_operator_after_common_values_and_histogram() {
        let skewed = project_column_statistic(
            "public",
            "t",
            20_000,
            2,
            false,
            &ColumnDef::nullable("d", ColumnType::Text),
            &CatalogColumnStatistic {
                column_name: "d".into(),
                row_count: 100,
                null_count: 0,
                distinct_count: 2,
                avg_width: Some(12),
                inherited: false,
                pg_stadistinct: Some(150.0),
                correlation: Some(-0.75),
                min_value: Some(Value::Str("a".into())),
                max_value: Some(Value::Str("x".repeat(101))),
                histogram: vec![Value::Str("c".into()), Value::Str("d".into())],
                mcv_values: vec![Value::Str("a".into())],
                mcv_frequencies: vec![0.9],
            },
        )
        .unwrap();
        assert_eq!(skewed.null_frac, 0.0);
        assert_eq!(skewed.avg_width, 12);
        assert_eq!(skewed.n_distinct, 150.0);
        assert_eq!(skewed.slots[0].kind, STATISTIC_KIND_MCV);
        assert_eq!(skewed.slots[0].operator, 98);
        assert_eq!(skewed.slots[0].collation, 100);
        assert_eq!(skewed.slots[1].kind, STATISTIC_KIND_HISTOGRAM);
        assert_eq!(skewed.slots[1].operator, 664);
        assert_eq!(skewed.slots[1].collation, 100);
        let correlation = &skewed.slots[2];
        assert_eq!(correlation.kind, STATISTIC_KIND_CORRELATION);
        assert_eq!(correlation.operator, skewed.slots[1].operator);
        assert_eq!(correlation.collation, skewed.slots[1].collation);
        assert_eq!(
            correlation.numbers,
            Value::Array(ArrayValue::try_new(vec![Value::Float(-0.75)]).unwrap())
        );
        assert_eq!(correlation.values, Value::Null);
        assert_eq!(skewed.slots[3].kind, 0);
    }

    #[test]
    fn xid_projection_uses_equality_operator_and_omits_histogram() {
        let xid_const = project_column_statistic(
            "public",
            "t",
            20_000,
            3,
            false,
            &ColumnDef::nullable("tx", ColumnType::Xid),
            &CatalogColumnStatistic {
                column_name: "tx".into(),
                row_count: 10,
                null_count: 0,
                distinct_count: 1,
                avg_width: Some(4),
                inherited: false,
                pg_stadistinct: Some(1.0),
                correlation: None,
                min_value: None,
                max_value: None,
                histogram: vec![Value::Int(1), Value::Int(2)],
                mcv_values: vec![Value::Int(42)],
                mcv_frequencies: vec![1.0],
            },
        )
        .unwrap();
        assert_eq!(xid_const.slots[0].kind, STATISTIC_KIND_MCV);
        assert_eq!(xid_const.slots[0].operator, 352);
        assert_eq!(xid_const.slots[1].kind, 0);
    }
}
