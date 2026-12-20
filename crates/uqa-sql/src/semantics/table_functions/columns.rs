//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Empty table-function descriptors produce final names without copying overwritten defaults or aliases.

use crate::SQLError;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

pub fn table_function_empty_schema_with_control(
    name: &str,
    output_name: &str,
    alias: Option<&str>,
    aliases: &[String],
    output_width: usize,
    ordinality: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<String>>, SQLError> {
    bound_table_function_empty_schema_with_control(
        name,
        None,
        output_name,
        alias,
        aliases,
        output_width,
        ordinality,
        control,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "describes a borrowed table-function call and its selected overload"
)]
pub fn bound_table_function_empty_schema_with_control(
    name: &str,
    binding: Option<&crate::ast::FunctionBinding>,
    output_name: &str,
    alias: Option<&str>,
    aliases: &[String],
    output_width: usize,
    ordinality: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<String>>, SQLError> {
    if binding
        .and_then(crate::ast::FunctionBinding::scalar_source_entry)
        .is_some()
    {
        return super::apply_table_function_aliases_with_control(
            &[alias.unwrap_or(output_name)],
            aliases,
            ordinality,
            control,
        );
    }
    let lower = crate::semantics::builtin_function_dispatch_name_with_control(name, control)?;
    let unnest = crate::catalog::builtin_routines::UnnestFunction::for_call(name, binding);
    let json = crate::catalog::builtin_routines::JSONFunction::table(name, binding);
    let defaults: &[&str] = match lower.as_str() {
        "pagerank" | "graph_pagerank" | "hits" | "graph_hits" | "betweenness"
        | "graph_betweenness" => &["_doc_id", "_score"],
        "rpq" => &["vertex_id"],
        "list_analyzers" => &["analyzer_name"],
        "analyze_text" => &["analysis"],
        "fts_index_stats" => &[
            "table_name",
            "field",
            "analyzer",
            "posting_count",
            "doc_length_count",
            "indexed_doc_count",
            "term_count",
            "total_field_length",
        ],
        "text_similarity_join"
        | "vector_similarity_join"
        | "graph_join"
        | "hybrid_join"
        | "cross_paradigm_join" => &["left_doc_id", "right_doc_id", "_score"],
        name => {
            super::FixedRecordOutput::for_call(name, binding).map_or(&[], |output| output.names)
        }
    };
    let width = if !defaults.is_empty() {
        defaults.len()
    } else if unnest.is_some() {
        output_width.max(1)
    } else if json.is_some()
        || crate::catalog::builtin_routines::SeriesFunction::recognizes(name, binding)
        || matches!(
            lower.as_str(),
            "pg_listening_channels"
                | "regexp_matches"
                | "regexp_split_to_table"
                | "string_to_table"
        )
    {
        1
    } else {
        if ordinality && aliases.len() > 1 {
            aliases.len() - 1
        } else {
            aliases.len()
        }
        .max(1)
    };
    let default = if let Some(column) = json.and_then(|function| function.element_column()) {
        column
    } else if unnest.is_some() && width > 1 {
        output_name
    } else {
        alias.unwrap_or(output_name)
    };
    let mut columns = ProductionVec::new(*control);
    columns.reserve(width + usize::from(ordinality))?;
    for position in 0..width + usize::from(ordinality) {
        let name = aliases.get(position).map_or_else(
            || {
                if position == width {
                    "ordinality"
                } else {
                    defaults.get(position).copied().unwrap_or(default)
                }
            },
            String::as_str,
        );
        columns.push_produced(control.copy_text(name)?)?;
    }
    Ok(columns.finish()?)
}
