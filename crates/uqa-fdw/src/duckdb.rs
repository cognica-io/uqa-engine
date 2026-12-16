//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `DuckDBFDWHandler`: in-process `DuckDB` foreign data wrapper.
//!
//! `DuckDB` SQL generation and execution: source-string normalization
//! ([`normalize_source`]), parameterized `WHERE` clause assembly
//! ([`build_where_clause`]), full `SELECT` builder ([`prepare_query`]),
//! and row materialization through the `duckdb` Rust crate.
//!
//! Server options (passed at the [`crate::ForeignServer`] level):
//!
//! * `database`   -- path to a `DuckDB` file (default `:memory:`).
//! * `extensions` -- comma-separated list of extensions to load.
//! * `s3_region`, `s3_access_key_id`, `s3_secret_access_key` --
//!   passed through to `SET s3_*`.
//!
//! Foreign table options (passed at [`crate::ForeignTable`]):
//!
//! * `source`            -- a `DuckDB` expression (e.g.
//!   `read_parquet('s3://...')`), an attached table name, or a bare
//!   file path that gets auto-wrapped in a `read_*()` call.
//! * `hive_partitioning` -- `"true"` to enable Hive-style partition
//!   discovery on auto-wrapped sources.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use uqa_core::{DecimalValue, TemporalValue, Value};

use crate::{FDWError, FDWHandler, FDWPredicate, ForeignServer, ForeignTable, PredicateOp, Row};

/// File extensions `DuckDB` reads natively through `read_*` table functions.
pub const FILE_READERS: &[(&str, &str)] = &[
    (".parquet", "read_parquet"),
    (".csv", "read_csv"),
    (".json", "read_json"),
    (".ndjson", "read_json"),
];

/// Wrap bare file paths in the appropriate `DuckDB` reader function.
///
/// * Sources that already contain `(` are returned unchanged
///   (already a function call).
/// * Sources ending with one of the known file extensions are
///   wrapped in `read_*('path')`. When `hive_partitioning` is true,
///   `, hive_partitioning = true` is appended.
/// * Everything else (bare table names, attached views) is returned
///   as-is.
pub fn normalize_source(source: &str, hive_partitioning: bool) -> String {
    if source.contains('(') {
        return source.to_string();
    }
    let lower = source.to_ascii_lowercase();
    for (ext, reader) in FILE_READERS {
        if lower.ends_with(ext) {
            return if hive_partitioning {
                format!(
                    "{reader}({}, hive_partitioning = true)",
                    quote_literal(source)
                )
            } else {
                format!("{reader}({})", quote_literal(source))
            };
        }
    }
    quote_identifier(source)
}

/// Convert pushdown predicates into a `DuckDB`-style `WHERE` clause with `?`
/// placeholders and a parameter vector.
///
/// Parameterized binding shields against SQL injection; the caller
/// ships `(sql, params)` to `duckdb::execute`.
pub fn build_where_clause(
    predicates: &[FDWPredicate],
) -> Result<(String, Vec<Value>), DuckDBPrepareError> {
    let mut clauses: Vec<String> = Vec::with_capacity(predicates.len());
    let mut params: Vec<Value> = Vec::new();
    for p in predicates {
        let column = quote_identifier(&p.column);
        match (&p.value, p.operator) {
            (Value::Null, PredicateOp::Eq) => {
                clauses.push(format!("{column} IS NULL"));
            }
            (Value::Null, PredicateOp::NotEq) => {
                clauses.push(format!("{column} IS NOT NULL"));
            }
            (Value::Null, operator) => {
                return Err(DuckDBPrepareError::InvalidPredicate(format!(
                    "{operator:?} cannot compare `{}` with NULL",
                    p.column
                )));
            }
            (Value::List(items), PredicateOp::In) => {
                if items.is_empty() {
                    clauses.push("FALSE".to_string());
                    continue;
                }
                let placeholders = items.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
                clauses.push(format!("{column} IN ({placeholders})"));
                params.extend(items.iter().cloned());
            }
            (_, PredicateOp::In) => {
                return Err(DuckDBPrepareError::InvalidPredicate(format!(
                    "IN on `{}` requires a list",
                    p.column
                )));
            }
            (_, op) => {
                let escape = matches!(
                    op,
                    PredicateOp::Like
                        | PredicateOp::NotLike
                        | PredicateOp::ILike
                        | PredicateOp::NotILike
                )
                .then_some(" ESCAPE '\\'")
                .unwrap_or_default();
                clauses.push(format!("{column} {} ?{escape}", op.sql_token()));
                params.push(p.value.clone());
            }
        }
    }
    Ok((clauses.join(" AND "), params))
}

/// Render a full `DuckDB` `SELECT cols FROM source` query with the
/// optional `WHERE ...` and `LIMIT n` tails appended. Returns
/// `(sql, params)` -- the bind values are in declaration order
/// matching the `?` placeholders.
pub fn prepare_query(
    table: &ForeignTable,
    columns: Option<&[String]>,
    predicates: &[FDWPredicate],
    limit: Option<u64>,
) -> Result<(String, Vec<Value>), DuckDBPrepareError> {
    let Some(source) = table.options.get("source") else {
        return Err(DuckDBPrepareError::MissingSource(table.name.clone()));
    };
    let hive = table
        .options
        .get("hive_partitioning")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let normalized = normalize_source(source, hive);

    let column_names = match columns {
        Some(cs) if !cs.is_empty() => cs.to_vec(),
        _ => table
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>(),
    };
    let cols = if column_names.is_empty() {
        "*".to_string()
    } else {
        column_names
            .iter()
            .map(|column| quote_identifier(column))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let mut sql = format!("SELECT {cols} FROM {normalized}");
    let (where_sql, params) = build_where_clause(predicates)?;
    if !where_sql.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&where_sql);
    }
    if let Some(n) = limit {
        write!(sql, " LIMIT {n}").map_err(|error| {
            DuckDBPrepareError::QueryConstruction(format!("append LIMIT: {error}"))
        })?;
    }

    Ok((sql, params))
}

#[derive(Debug, Clone)]
pub struct DuckDBHandler {
    server: ForeignServer,
}

impl DuckDBHandler {
    pub fn new(server: ForeignServer) -> Self {
        Self { server }
    }

    fn open_connection(&self) -> Result<::duckdb::Connection, FDWError> {
        let database = self
            .server
            .options
            .get("database")
            .map_or(":memory:", String::as_str);
        let conn = if database == ":memory:" {
            ::duckdb::Connection::open_in_memory()?
        } else {
            ::duckdb::Connection::open(database)?
        };
        apply_server_options(&conn, &self.server)?;
        Ok(conn)
    }
}

impl FDWHandler for DuckDBHandler {
    fn scan(
        &self,
        table: &ForeignTable,
        columns: Option<&[String]>,
        predicates: &[FDWPredicate],
        limit: Option<u64>,
    ) -> Result<Vec<Row>, FDWError> {
        let (sql, params) = prepare_query(table, columns, predicates, limit)?;
        let conn = self.open_connection()?;
        let mut stmt = conn.prepare(&sql)?;
        let output_columns = output_columns(table, columns);
        let bind_values = duckdb_parameters(&params)?;
        let mapped = stmt.query_map(::duckdb::params_from_iter(bind_values.iter()), |row| {
            let mut out = Vec::with_capacity(output_columns.len());
            for (idx, name) in output_columns.iter().enumerate() {
                let value: ::duckdb::types::Value = row.get(idx)?;
                out.push((name.clone(), value));
            }
            Ok(out)
        })?;

        let mut rows = Vec::new();
        for row in mapped {
            let mut converted = Row::new();
            for (name, value) in row? {
                converted.insert(name, duck_value_to_uqa(value)?);
            }
            rows.push(converted);
        }
        Ok(rows)
    }
}

fn output_columns(table: &ForeignTable, columns: Option<&[String]>) -> Vec<String> {
    match columns {
        Some(cols) if !cols.is_empty() => cols.to_vec(),
        _ => table.columns.iter().map(|c| c.name.clone()).collect(),
    }
}

fn apply_server_options(
    conn: &::duckdb::Connection,
    server: &ForeignServer,
) -> Result<(), FDWError> {
    if let Some(extensions) = server.options.get("extensions") {
        for ext in extensions
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !ext.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(FDWError::Other(format!(
                    "Invalid DuckDB extension name `{ext}`"
                )));
            }
            conn.execute_batch(&format!("LOAD {ext}"))?;
        }
    }

    for key in [
        "s3_region",
        "s3_access_key_id",
        "s3_secret_access_key",
        "s3_endpoint",
        "s3_url_style",
    ] {
        if let Some(value) = server.options.get(key) {
            conn.execute_batch(&format!("SET {key} = {}", quote_literal(value)))?;
        }
    }
    Ok(())
}

fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn quote_identifier(value: &str) -> String {
    value
        .split('.')
        .map(|part| {
            if part == "*" {
                "*".to_string()
            } else {
                format!("\"{}\"", part.replace('"', "\"\""))
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

fn duckdb_parameters(values: &[Value]) -> Result<Vec<::duckdb::types::Value>, FDWError> {
    values.iter().map(duckdb_parameter).collect()
}

fn duckdb_parameter(value: &Value) -> Result<::duckdb::types::Value, FDWError> {
    use ::duckdb::types::{TimeUnit, Value as DuckValue};
    Ok(match value {
        Value::Null => DuckValue::Null,
        Value::Void => {
            return Err(FDWError::UnsupportedValue(
                "void values cannot be bound to DuckDB parameters".into(),
            ));
        }
        Value::Datum(_) => {
            return Err(FDWError::UnsupportedValue("encoded SQL datums need physical interpretation before binding to DuckDB parameters".into()));
        }
        Value::Extension(_) => {
            return Err(FDWError::UnsupportedValue(
                "extension values require a bound type output function".into(),
            ));
        }
        Value::Enum(_) => {
            return Err(FDWError::UnsupportedValue(
                "enum values need catalog label output before binding to DuckDB parameters".into(),
            ));
        }
        Value::TupleIdentifier(_) => {
            return Err(FDWError::UnsupportedValue(
                "PostgreSQL tuple identifiers have no typed DuckDB parameter carrier".into(),
            ));
        }
        Value::LogSequenceNumber(_) => {
            return Err(FDWError::UnsupportedValue(
                "PostgreSQL log sequence numbers have no typed DuckDB parameter carrier".into(),
            ));
        }
        Value::BitString(_) => {
            return Err(FDWError::UnsupportedValue(
                "bit strings have no typed DuckDB parameter carrier".into(),
            ));
        }
        Value::Bool(v) => DuckValue::Boolean(*v),
        Value::Int(v) => DuckValue::BigInt(*v),
        Value::Float(v) => DuckValue::Double(*v),
        Value::Decimal(v) => DuckValue::Text(v.to_sql_string()),
        Value::Str(v) => DuckValue::Text(v.clone()),
        Value::FixedChar(v) => DuckValue::Text(v.trim_end_matches(' ').to_string()),
        Value::Bytes(v) => DuckValue::Blob(v.clone()),
        Value::Temporal(TemporalValue::Date { days }) => DuckValue::Date32(*days),
        Value::Temporal(TemporalValue::Time { micros }) => {
            DuckValue::Time64(TimeUnit::Microsecond, *micros)
        }
        Value::Temporal(
            TemporalValue::Timestamp {
                postgres_micros: micros,
            }
            | TemporalValue::TimestampTz {
                postgres_micros: micros,
            },
        ) => DuckValue::Timestamp(TimeUnit::Microsecond, postgres_to_duck_timestamp(*micros)?),
        Value::Temporal(TemporalValue::Interval {
            months,
            days,
            micros,
        }) => {
            let nanos = micros.checked_mul(1_000).ok_or_else(|| {
                FDWError::UnsupportedValue(format!(
                    "interval microseconds {micros} exceed DuckDB's nanosecond range"
                ))
            })?;
            DuckValue::Interval {
                months: *months,
                days: *days,
                nanos,
            }
        }
        Value::Temporal(TemporalValue::TimeTz { .. }) => {
            return Err(FDWError::UnsupportedValue(
                "TIME WITH TIME ZONE cannot be bound losslessly to DuckDB".into(),
            ));
        }
        Value::Json(value) | Value::JsonB(value) => DuckValue::Text(value.clone()),
        Value::Array(array) => {
            if array.lower_bounds().iter().any(|lower| *lower != 1) {
                return Err(FDWError::UnsupportedValue(
                    "DuckDB cannot preserve PostgreSQL array lower bounds".into(),
                ));
            }
            DuckValue::List(duckdb_parameters(array.elements())?)
        }
        Value::List(items) => DuckValue::List(duckdb_parameters(items)?),
        Value::LegacyVector(_) => {
            return Err(FDWError::UnsupportedValue(
                "DuckDB cannot preserve PostgreSQL legacy vector types and lower bounds".into(),
            ));
        }
        Value::Row(_) | Value::Record(_) | Value::Map(_) => {
            return Err(FDWError::UnsupportedValue(
                "composite and map literals cannot be bound to DuckDB parameters".into(),
            ));
        }
    })
}

fn postgres_to_duck_timestamp(postgres_micros: i64) -> Result<i64, FDWError> {
    match postgres_micros {
        i64::MIN => Ok(-i64::MAX),
        i64::MAX => Ok(i64::MAX),
        value => value
            .checked_add(uqa_core::POSTGRES_EPOCH_MICROS)
            .filter(|value| *value != i64::MAX && *value != -i64::MAX)
            .ok_or_else(|| {
                FDWError::UnsupportedValue(
                    "timestamp exceeds DuckDB's Unix microsecond carrier".into(),
                )
            }),
    }
}

fn duck_value_to_uqa(value: ::duckdb::types::Value) -> Result<Value, FDWError> {
    use ::duckdb::types::Value as DuckValue;
    Ok(match value {
        DuckValue::Null => Value::Null,
        DuckValue::Boolean(v) => Value::Bool(v),
        DuckValue::TinyInt(v) => Value::Int(i64::from(v)),
        DuckValue::SmallInt(v) => Value::Int(i64::from(v)),
        DuckValue::Int(v) => Value::Int(i64::from(v)),
        DuckValue::BigInt(v) => Value::Int(v),
        DuckValue::HugeInt(v) => Value::Int(i64::try_from(v).map_err(|_| {
            FDWError::UnsupportedValue(format!(
                "DuckDB HUGEINT value {v} is outside UQA's signed integer range"
            ))
        })?),
        DuckValue::UTinyInt(v) => Value::Int(i64::from(v)),
        DuckValue::USmallInt(v) => Value::Int(i64::from(v)),
        DuckValue::UInt(v) => Value::Int(i64::from(v)),
        DuckValue::UBigInt(v) => Value::Int(i64::try_from(v).map_err(|_| {
            FDWError::UnsupportedValue(format!(
                "DuckDB UBIGINT value {v} is outside UQA's signed integer range"
            ))
        })?),
        DuckValue::Float(v) => Value::Float(f64::from(v)),
        DuckValue::Double(v) => Value::Float(v),
        DuckValue::Decimal(v) => {
            let text = v.to_string();
            Value::Decimal(DecimalValue::parse(&text).ok_or_else(|| {
                FDWError::UnsupportedValue(format!(
                    "DuckDB DECIMAL value `{text}` exceeds UQA's decimal range"
                ))
            })?)
        }
        DuckValue::Timestamp(unit, v) => Value::Temporal(TemporalValue::Timestamp {
            postgres_micros: duck_timestamp_micros(unit, v)?,
        }),
        DuckValue::Text(v) | DuckValue::Enum(v) => Value::Str(v),
        DuckValue::Blob(v) => Value::Bytes(v),
        DuckValue::Date32(days) => Value::Temporal(TemporalValue::Date { days }),
        DuckValue::Time64(unit, v) => Value::Temporal(TemporalValue::Time {
            micros: duck_time_to_micros(unit, v, "time")?,
        }),
        DuckValue::Interval {
            months,
            days,
            nanos,
        } => {
            if nanos.rem_euclid(1_000) != 0 {
                return Err(FDWError::UnsupportedValue(format!(
                    "DuckDB interval has sub-microsecond precision: {nanos} nanoseconds"
                )));
            }
            Value::Temporal(TemporalValue::Interval {
                months,
                days,
                micros: nanos / 1_000,
            })
        }
        DuckValue::List(items) | DuckValue::Array(items) => Value::List(
            items
                .into_iter()
                .map(duck_value_to_uqa)
                .collect::<Result<Vec<_>, _>>()?,
        ),
        DuckValue::Struct(fields) => Value::Map(
            fields
                .iter()
                .map(|(key, value)| Ok((key.clone(), duck_value_to_uqa(value.clone())?)))
                .collect::<Result<BTreeMap<_, _>, FDWError>>()?,
        ),
        DuckValue::Map(fields) => Value::Map(
            fields
                .iter()
                .map(|(key, value)| {
                    Ok((
                        duck_value_key_to_string(key.clone())?,
                        duck_value_to_uqa(value.clone())?,
                    ))
                })
                .collect::<Result<BTreeMap<_, _>, FDWError>>()?,
        ),
        DuckValue::Union(v) => duck_value_to_uqa(*v)?,
        _ => {
            return Err(FDWError::UnsupportedValue(
                "DuckDB returned a value type that this UQA version does not support".into(),
            ));
        }
    })
}

fn duck_value_key_to_string(value: ::duckdb::types::Value) -> Result<String, FDWError> {
    match duck_value_to_uqa(value)? {
        Value::Str(value) => Ok(value),
        other => Err(FDWError::UnsupportedValue(format!(
            "DuckDB MAP key {other:?} cannot be represented as a UQA string key"
        ))),
    }
}

fn duck_timestamp_micros(unit: ::duckdb::types::TimeUnit, value: i64) -> Result<i64, FDWError> {
    use ::duckdb::types::TimeUnit;
    if value == i64::MAX {
        return Ok(i64::MAX);
    }
    if value == -i64::MAX {
        return Ok(i64::MIN);
    }
    let unix_micros = match unit {
        TimeUnit::Second => i128::from(value) * 1_000_000,
        TimeUnit::Millisecond => i128::from(value) * 1_000,
        TimeUnit::Microsecond => i128::from(value),
        TimeUnit::Nanosecond => i128::from(duck_time_to_micros(unit, value, "timestamp")?),
    };
    i64::try_from(unix_micros - i128::from(uqa_core::POSTGRES_EPOCH_MICROS))
        .ok()
        .filter(|micros| TemporalValue::timestamp_micros_in_range(*micros))
        .ok_or_else(|| {
            FDWError::UnsupportedValue(format!(
                "DuckDB timestamp value {value} is outside UQA's microsecond range"
            ))
        })
}

fn duck_time_to_micros(
    unit: ::duckdb::types::TimeUnit,
    value: i64,
    context: &str,
) -> Result<i64, FDWError> {
    use ::duckdb::types::TimeUnit;
    match unit {
        TimeUnit::Second => value.checked_mul(1_000_000).ok_or_else(|| {
            FDWError::UnsupportedValue(format!(
                "DuckDB {context} value {value} is outside UQA's microsecond range"
            ))
        }),
        TimeUnit::Millisecond => value.checked_mul(1_000).ok_or_else(|| {
            FDWError::UnsupportedValue(format!(
                "DuckDB {context} value {value} is outside UQA's microsecond range"
            ))
        }),
        TimeUnit::Microsecond => Ok(value),
        TimeUnit::Nanosecond if value.rem_euclid(1_000) == 0 => Ok(value / 1_000),
        TimeUnit::Nanosecond => Err(FDWError::UnsupportedValue(format!(
            "DuckDB {context} value {value} has sub-microsecond precision"
        ))),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DuckDBPrepareError {
    #[error("Foreign table `{0}` missing required option `source`")]
    MissingSource(String),
    #[error("Invalid DuckDB pushdown predicate: {0}")]
    InvalidPredicate(String),
    #[error("Failed to construct DuckDB query: {0}")]
    QueryConstruction(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_parameters_and_results_preserve_both_epochs_and_infinities() {
        use ::duckdb::types::{TimeUnit, Value as DuckValue};
        let connection = ::duckdb::Connection::open_in_memory().unwrap();
        for source in [
            "1970-01-01 00:00:00",
            "1969-12-31 23:59:59.999999",
            "2000-01-01 00:00:00",
            "infinity",
            "-infinity",
        ] {
            let expected = Value::Temporal(TemporalValue::parse_timestamp(source).unwrap());
            let parameter = duckdb_parameter(&expected).unwrap();
            let returned: DuckValue = connection
                .query_row(
                    "SELECT CAST(? AS TIMESTAMP)",
                    ::duckdb::params![parameter],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(duck_value_to_uqa(returned).unwrap(), expected, "{source}");
        }
        let value =
            duck_value_to_uqa(DuckValue::Timestamp(TimeUnit::Second, 9_224_318_015_999)).unwrap();
        let Value::Temporal(value) = value else {
            panic!("timestamp carrier");
        };
        assert_eq!(value.to_sql_string(), "294276-12-31 23:59:59");
        assert!(duckdb_parameter(&Value::Temporal(value)).is_err());
    }
    use crate::{ColumnDef, ColumnType};
    use std::collections::BTreeMap;

    fn books_table_with_source(source: &str) -> ForeignTable {
        let mut options = BTreeMap::new();
        options.insert("source".to_string(), source.to_string());
        ForeignTable {
            name: "books".into(),
            server_name: "duck".into(),
            columns: vec![
                ColumnDef {
                    name: "id".into(),
                    ty: ColumnType::Integer,
                },
                ColumnDef {
                    name: "title".into(),
                    ty: ColumnType::Text,
                },
            ],
            options,
        }
    }

    #[test]
    fn normalize_source_wraps_parquet_path() {
        let s = normalize_source("/data/books.parquet", false);
        assert_eq!(s, "read_parquet('/data/books.parquet')");
    }

    #[test]
    fn normalize_source_appends_hive_partitioning() {
        let s = normalize_source("/data/books.parquet", true);
        assert_eq!(
            s,
            "read_parquet('/data/books.parquet', hive_partitioning = true)"
        );
    }

    #[test]
    fn normalize_source_passes_function_calls_through() {
        let s = normalize_source("read_csv('s3://bucket/key.csv', delim = '|')", false);
        assert_eq!(s, "read_csv('s3://bucket/key.csv', delim = '|')");
    }

    #[test]
    fn normalize_source_passes_table_names_through() {
        let s = normalize_source("attached_db.books", false);
        assert_eq!(s, "\"attached_db\".\"books\"");
    }

    #[test]
    fn build_where_clause_emits_placeholders_and_params() {
        let preds = vec![
            FDWPredicate {
                column: "year".into(),
                operator: PredicateOp::Eq,
                value: Value::Int(2024),
            },
            FDWPredicate {
                column: "country".into(),
                operator: PredicateOp::In,
                value: Value::List(vec![Value::Str("US".into()), Value::Str("KR".into())]),
            },
        ];
        let (sql, params) = build_where_clause(&preds).unwrap();
        assert_eq!(sql, "\"year\" = ? AND \"country\" IN (?, ?)");
        assert_eq!(params.len(), 3);
    }

    #[test]
    fn build_where_clause_handles_null_branch() {
        let preds = vec![FDWPredicate {
            column: "deleted_at".into(),
            operator: PredicateOp::Eq,
            value: Value::Null,
        }];
        let (sql, params) = build_where_clause(&preds).unwrap();
        assert_eq!(sql, "\"deleted_at\" IS NULL");
        assert_eq!(params.len(), 0);
    }

    #[test]
    fn prepare_query_assembles_select_with_where_and_limit() {
        let table = books_table_with_source("/data/books.parquet");
        let preds = vec![FDWPredicate {
            column: "year".into(),
            operator: PredicateOp::Eq,
            value: Value::Int(2024),
        }];
        let (sql, params) = prepare_query(&table, None, &preds, Some(10)).unwrap();
        assert!(sql.contains("read_parquet('/data/books.parquet')"));
        assert!(sql.contains(" WHERE \"year\" = ?"));
        assert!(sql.ends_with(" LIMIT 10"));
        assert_eq!(params.len(), 1);
    }

    #[test]
    fn prepare_query_errors_when_source_missing() {
        let table = ForeignTable {
            name: "books".into(),
            server_name: "duck".into(),
            columns: vec![],
            options: BTreeMap::new(),
        };
        let err = prepare_query(&table, None, &[], None).unwrap_err();
        assert!(matches!(
            err,
            DuckDBPrepareError::MissingSource(name) if name == "books"
        ));
    }

    #[test]
    fn prepare_query_projects_specific_columns() {
        let table = books_table_with_source("books");
        let cols = ["title".to_string()];
        let (sql, _) = prepare_query(&table, Some(&cols), &[], None).unwrap();
        assert!(sql.starts_with("SELECT \"title\" FROM"));
    }

    #[test]
    fn malformed_predicates_and_out_of_range_values_fail() {
        for kind in [
            uqa_core::LegacyVectorKind::SmallInteger,
            uqa_core::LegacyVectorKind::Oid,
        ] {
            let vector = uqa_core::LegacyVectorValue::try_new(kind, vec![Value::Int(1)]).unwrap();
            assert!(matches!(
                duckdb_parameter(&Value::LegacyVector(vector)),
                Err(FDWError::UnsupportedValue(_))
            ));
        }
        let predicate = FDWPredicate {
            column: "id".into(),
            operator: PredicateOp::In,
            value: Value::Int(1),
        };
        assert!(build_where_clause(&[predicate]).is_err());
        assert!(duck_value_to_uqa(::duckdb::types::Value::UBigInt(u64::MAX)).is_err());
        assert!(duck_value_to_uqa(::duckdb::types::Value::Timestamp(
            ::duckdb::types::TimeUnit::Second,
            i64::MAX - 1,
        ))
        .is_err());
        let nanos_error = duck_value_to_uqa(::duckdb::types::Value::Timestamp(
            ::duckdb::types::TimeUnit::Nanosecond,
            1_001,
        ))
        .expect_err("sub-microsecond timestamps must not be truncated");
        assert!(nanos_error.to_string().contains("sub-microsecond"));
    }

    #[test]
    fn parameter_sequences_keep_order_and_nulls_and_reject_shifted_arrays() {
        use ::duckdb::types::Value as DuckValue;
        use uqa_core::ArrayValue;

        let items = vec![Value::Int(2), Value::Null, Value::Int(1)];
        let converted = duckdb_parameters(&items).unwrap();
        assert_eq!(
            converted,
            [DuckValue::BigInt(2), DuckValue::Null, DuckValue::BigInt(1)]
        );
        let list = Value::List(items.clone());
        let array = Value::Array(ArrayValue::try_new(items.clone()).unwrap());
        let expected = DuckValue::List(converted);
        assert_eq!(
            duckdb_parameters(&[array, list]).unwrap(),
            [expected.clone(), expected]
        );
        let shifted = Value::Array(ArrayValue::with_lower_bounds(items, vec![0]).unwrap());
        assert!(matches!(
            duckdb_parameters(&[Value::List(vec![shifted])]),
            Err(FDWError::UnsupportedValue(_))
        ));
    }

    fn assert_unsupported_parameter(scalar: Value, expected: &str) {
        let array = Value::Array(uqa_core::ArrayValue::try_new(vec![scalar.clone()]).unwrap());
        for value in [scalar, array] {
            for parameter in [value.clone(), Value::List(vec![Value::Null, value])] {
                assert!(matches!(
                    duckdb_parameters(&[Value::Int(1), parameter]),
                    Err(FDWError::UnsupportedValue(message)) if message == expected
                ));
            }
        }
    }

    #[test]
    fn log_position_parameters_preserve_the_typed_transport_boundary() {
        assert_unsupported_parameter(
            Value::LogSequenceNumber(uqa_core::LogSequenceNumber(u64::MAX)),
            "PostgreSQL log sequence numbers have no typed DuckDB parameter carrier",
        );
    }

    #[test]
    fn bit_parameters_preserve_the_typed_transport_boundary() {
        for (bytes, length) in [(vec![], 0), (vec![0x80], 1), (vec![0x80], 8)] {
            let bit =
                Value::BitString(uqa_core::BitStringValue::try_from_packed(bytes, length).unwrap());
            assert_unsupported_parameter(bit, "bit strings have no typed DuckDB parameter carrier");
        }
    }

    #[test]
    fn duckdb_handler_scans_real_database_with_pushdown() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("books.duckdb");
        {
            let conn = ::duckdb::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE books (id INTEGER, title TEXT, year INTEGER);
                 INSERT INTO books VALUES
                   (1, 'Rust', 2024),
                   (2, 'Python', 2023),
                   (3, 'UQA', 2024),
                   (4, 'R_st', 2024);",
            )
            .unwrap();
        }

        let server = ForeignServer {
            name: "duck".into(),
            fdw_type: "duckdb_fdw".into(),
            options: [(
                "database".to_string(),
                db_path.to_string_lossy().into_owned(),
            )]
            .into_iter()
            .collect(),
        };
        let table = books_table_with_source("books");
        let handler = DuckDBHandler::new(server);
        let cols = ["title".to_string()];
        let rows = handler
            .scan(
                &table,
                Some(&cols),
                &[FDWPredicate {
                    column: "year".into(),
                    operator: PredicateOp::Eq,
                    value: Value::Int(2024),
                }],
                Some(1),
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("title"), Some(&Value::Str("Rust".into())));
        assert!(!rows[0].contains_key("id"));

        let rows = handler
            .scan(
                &table,
                Some(&cols),
                &[FDWPredicate {
                    column: "title".into(),
                    operator: PredicateOp::Like,
                    value: Value::Str(r"R\_st".into()),
                }],
                None,
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("title"), Some(&Value::Str("R_st".into())));
    }
}
