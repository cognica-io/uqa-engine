//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 semantics encoded as engine tests.
//!
//! Every expectation in this file was verified against a live
//! `PostgreSQL` 18.4 instance (the `uqa-pg18` differential-testing
//! container driven by `tests/parity/pg18/run_diff.py`); the tests
//! themselves run without docker.

use uqa_core::{ArrayValue, DecimalValue, TemporalValue, Value};
use uqa_engine::Engine;

#[path = "pg18_semantics/date_timestamp_comparison.rs"]
mod date_timestamp_comparison;
#[path = "pg18_semantics/dml_source_lists.rs"]
mod dml_source_lists;
#[path = "pg18_semantics/interval_arithmetic.rs"]
mod interval_arithmetic;
#[path = "pg18_semantics/jsonb_comparisons.rs"]
mod jsonb_comparisons;
#[path = "pg18_semantics/temporal_carriers.rs"]
mod temporal_carriers;
#[path = "pg18_semantics/temporal_consumers.rs"]
mod temporal_consumers;

fn engine() -> Engine {
    Engine::new()
}

fn scalar(engine: &Engine, sql: &str) -> Value {
    let result = engine
        .sql(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    let column = result.columns.first().expect("one column").clone();
    result.rows[0].get(&column).cloned().unwrap_or(Value::Null)
}

fn scalar_err(engine: &Engine, sql: &str) -> String {
    engine.sql(sql, &[]).unwrap_err().to_string()
}

fn text(engine: &Engine, sql: &str) -> String {
    let result = engine
        .sql(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    if result.column_types.first() == Some(&Some(uqa_sql::ColumnType::Regtype)) {
        let value = &result.rows[0][&result.columns[0]];
        return uqa_engine::sql::format_postgres_text(
            value,
            &uqa_sql::ColumnType::Regtype,
            Some(engine),
        )
        .unwrap();
    }
    match result.rows[0]
        .get(&result.columns[0])
        .cloned()
        .unwrap_or(Value::Null)
    {
        Value::Str(s) => s,
        Value::Temporal(t) => t.to_sql_string(),
        Value::Decimal(d) => d.to_sql_string(),
        other => panic!("expected text-like value for {sql}, got {other:?}"),
    }
}

fn dec(text: &str) -> Value {
    Value::Decimal(DecimalValue::parse(text).unwrap())
}

fn array(elements: Vec<Value>) -> Value {
    Value::Array(ArrayValue::try_new(elements).unwrap())
}

fn bounded_array(elements: Vec<Value>, lower_bounds: Vec<i32>) -> Value {
    Value::Array(ArrayValue::with_lower_bounds(elements, lower_bounds).unwrap())
}

#[path = "pg18_semantics/arithmetic_and_casts.rs"]
mod arithmetic_and_casts;
#[path = "pg18_semantics/array_containment.rs"]
mod array_containment;
#[path = "pg18_semantics/array_transforms.rs"]
mod array_transforms;
#[path = "pg18_semantics/assignment_subscripts.rs"]
mod assignment_subscripts;
#[path = "pg18_semantics/checksums.rs"]
mod checksums;
#[path = "pg18_semantics/collation_case_mapping.rs"]
mod collation_case_mapping;
#[path = "pg18_semantics/comparisons_and_arrays.rs"]
mod comparisons_and_arrays;
#[path = "pg18_semantics/concatenation.rs"]
mod concatenation;
#[path = "pg18_semantics/constraint_information.rs"]
mod constraint_information;
#[path = "pg18_semantics/drop_owned.rs"]
mod drop_owned;
#[path = "pg18_semantics/floating_point_width.rs"]
mod floating_point_width;
#[path = "pg18_semantics/gamma_functions.rs"]
mod gamma_functions;
#[path = "pg18_semantics/interval_style.rs"]
mod interval_style;
#[path = "pg18_semantics/json_operators.rs"]
mod json_operators;
#[path = "pg18_semantics/json_strip_nulls.rs"]
mod json_strip_nulls;
#[path = "pg18_semantics/md5_overloads.rs"]
mod md5_overloads;
#[path = "pg18_semantics/numeric_comparisons.rs"]
mod numeric_comparisons;
#[path = "pg18_semantics/numeric_exactness.rs"]
mod numeric_exactness;
#[path = "pg18_semantics/numeric_power_statistics.rs"]
mod numeric_power_statistics;
#[path = "pg18_semantics/ordered_mode.rs"]
mod ordered_mode;
#[path = "pg18_semantics/pattern_escape.rs"]
mod pattern_escape;
#[path = "pg18_semantics/pattern_operators.rs"]
mod pattern_operators;
#[path = "pg18_semantics/pg18_additions.rs"]
mod pg18_additions;
#[path = "pg18_semantics/range_datums.rs"]
mod range_datums;
#[path = "pg18_semantics/range_elements.rs"]
mod range_elements;
#[path = "pg18_semantics/range_input.rs"]
mod range_input;
#[path = "pg18_semantics/range_peers.rs"]
mod range_peers;
#[path = "pg18_semantics/range_rowsets.rs"]
mod range_rowsets;
#[path = "pg18_semantics/range_subtype_distance.rs"]
mod range_subtype_distance;
#[path = "pg18_semantics/regexp_matches.rs"]
mod regexp_matches;
#[path = "pg18_semantics/regexp_search_loop.rs"]
mod regexp_search_loop;
#[path = "pg18_semantics/regexp_split.rs"]
mod regexp_split;
#[path = "pg18_semantics/regular_expression_identities.rs"]
mod regular_expression_identities;
#[path = "pg18_semantics/reverse_overloads.rs"]
mod reverse_overloads;
#[path = "pg18_semantics/review_regressions.rs"]
mod review_regressions;
#[path = "pg18_semantics/set_returning_contexts.rs"]
mod set_returning_contexts;
#[path = "pg18_semantics/sql_value_clock.rs"]
mod sql_value_clock;
#[path = "pg18_semantics/string_binary_lengths.rs"]
mod string_binary_lengths;
#[path = "pg18_semantics/strings_and_bytea.rs"]
mod strings_and_bytea;
#[path = "pg18_semantics/substring_patterns.rs"]
mod substring_patterns;
#[path = "pg18_semantics/temporal.rs"]
mod temporal;
#[path = "pg18_semantics/temporal_comparisons.rs"]
mod temporal_comparisons;
#[path = "pg18_semantics/temporal_infinity.rs"]
mod temporal_infinity;
#[path = "pg18_semantics/three_valued_logic.rs"]
mod three_valued_logic;
#[path = "pg18_semantics/to_reg_lookups.rs"]
mod to_reg_lookups;

#[path = "pg18_semantics/schema_drop.rs"]
mod schema_drop;

#[path = "pg18_semantics/stored_relation_drop.rs"]
mod stored_relation_drop;

#[path = "pg18_semantics/domain_drop.rs"]
mod domain_drop;

#[path = "pg18_semantics/stored_column_rename.rs"]
mod stored_column_rename;

#[path = "pg18_semantics/stored_column_drop.rs"]
mod stored_column_drop;

#[path = "pg18_semantics/stored_column_alias_drop.rs"]
mod stored_column_alias_drop;

#[path = "pg18_semantics/builtin_routine_identities.rs"]
mod builtin_routine_identities;

#[path = "pg18_semantics/date_trunc_interval.rs"]
mod date_trunc_interval;

#[path = "pg18_semantics/integer_bitwise.rs"]
mod integer_bitwise;
#[path = "pg18_semantics/numeric_routine_identities.rs"]
mod numeric_routine_identities;

#[path = "pg18_semantics/date_trunc_timezone.rs"]
mod date_trunc_timezone;

#[path = "pg18_semantics/finite_extraction.rs"]
mod finite_extraction;

#[path = "pg18_semantics/builtin_sqlbody.rs"]
mod builtin_sqlbody;

#[path = "pg18_semantics/parser_settings.rs"]
mod parser_settings;

#[path = "pg18_semantics/function_definition.rs"]
mod function_definition;

#[path = "pg18_semantics/datestyle.rs"]
mod datestyle;

#[path = "pg18_semantics/array_inspection_identities.rs"]
mod array_inspection_identities;

#[path = "pg18_semantics/multiple_column_assignment.rs"]
mod multiple_column_assignment;

#[path = "pg18_semantics/relation_attribute_slots.rs"]
mod relation_attribute_slots;

#[path = "pg18_semantics/zoned_interval.rs"]
mod zoned_interval;

#[path = "pg18_semantics/generated_concatenation.rs"]
mod generated_concatenation;

#[path = "pg18_semantics/constraint_expressions.rs"]
mod constraint_expressions;

#[path = "pg18_semantics/unicode_forms.rs"]
mod unicode_forms;

#[path = "pg18_semantics/composite_stars.rs"]
mod composite_stars;
#[path = "pg18_semantics/standard_calls.rs"]
mod standard_calls;

#[path = "pg18_semantics/transaction_age.rs"]
mod transaction_age;
