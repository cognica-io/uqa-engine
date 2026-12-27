//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! PL/pgSQL parser invocation, datum lowering, and condition normalization.

use super::lowering_expression::lower_sourced_statement;
use super::options::{compile_options, CompileOptions, VariableConflict};
use super::{
    condition_sqlstate, ensure_single_tag, expect_tag, json_bool_or_false, json_kind,
    json_optional_i64, json_usize_or_zero, lower_block, lower_cursor_scroll_options, lower_expr,
    normalize_plpgsql_type, optional_array, require, require_nonempty_str,
    validate_assignable_datum, CreateFunction, FunctionBody, FunctionParamMode, FunctionReturns,
    JSONValue, PLpgSQLCompilationIdentity, PLpgSQLCompileMode, PLpgSQLCursor, PLpgSQLDatum,
    PLpgSQLFunction, PLpgSQLRowField, PLpgSQLVar, Result, RoutineColumnTypeReference, SQLError,
};

pub fn parse_function(def: &CreateFunction) -> Result<PLpgSQLFunction> {
    let FunctionBody::Source(body) = &def.body else {
        return Err(SQLError::Internal(
            "PL/pgSQL parser invoked on a SQL-standard body".into(),
        ));
    };
    let text = synthesize_create_text(def, body, &|type_name| Ok(type_name.to_string()))?;
    Ok(bind_compilation(
        parse_plpgsql_text(&text)?,
        body,
        Some(&def.returns),
    ))
}

/// Parse a stored routine using the engine's catalog type snapshot.
pub fn parse_function_with_catalog(
    def: &CreateFunction,
    catalog: &pg_query::PlpgsqlCatalog,
) -> Result<PLpgSQLFunction> {
    parse_function_with_catalog_mode(def, catalog, PLpgSQLCompileMode::Validate)
}

pub fn parse_function_with_catalog_mode(
    def: &CreateFunction,
    catalog: &pg_query::PlpgsqlCatalog,
    mode: PLpgSQLCompileMode,
) -> Result<PLpgSQLFunction> {
    let FunctionBody::Source(body) = &def.body else {
        return Err(SQLError::Internal(
            "PL/pgSQL parser invoked on a SQL-standard body".into(),
        ));
    };
    let text = synthesize_create_text(def, body, &|type_name| {
        catalog_type_spelling(catalog, type_name)
    })?;
    Ok(bind_compilation(
        lower_plpgsql_json(
            &crate::parser::parse_plpgsql_mode(&text, Some(catalog), mode)?,
            mode,
        )?,
        body,
        Some(&def.returns),
    ))
}

/// Signatures name user-defined types by identity; the synthesized declaration spells them by their current qualified name, which the snapshot resolves to the same OID.
fn catalog_type_spelling(catalog: &pg_query::PlpgsqlCatalog, type_name: &str) -> Result<String> {
    let Some(identity) = crate::ast::UserTypeIdentity::parse(type_name) else {
        return Ok(type_name.to_string());
    };
    let missing = || SQLError::Internal(format!("cache lookup failed for type {}", identity.oid));
    let ty = catalog
        .types
        .iter()
        .find(|ty| ty.oid == identity.oid)
        .ok_or_else(missing)?;
    let schema = catalog
        .namespaces
        .iter()
        .find_map(|(name, oid)| (*oid == ty.namespace_oid).then_some(name))
        .ok_or_else(missing)?;
    Ok(format!(
        "{}.{}{}",
        quote_ident(schema),
        quote_ident(&ty.name),
        "[]".repeat(identity.dimensions)
    ))
}

/// Parse an anonymous block using the engine's catalog type snapshot.
pub fn parse_do_block_with_catalog(
    body: &str,
    catalog: &pg_query::PlpgsqlCatalog,
) -> Result<PLpgSQLFunction> {
    parse_anonymous_block(body, Some(catalog))
}

/// Parse a `DO $$ ... $$` body through `PostgreSQL`'s native inline-code path.
pub fn parse_do_block(body: &str) -> Result<PLpgSQLFunction> {
    parse_anonymous_block(body, None)
}

fn parse_anonymous_block(
    body: &str,
    catalog: Option<&pg_query::PlpgsqlCatalog>,
) -> Result<PLpgSQLFunction> {
    let tag = fresh_dollar_tag(body);
    Ok(bind_compilation(
        lower_plpgsql_json(
            &crate::parser::parse_plpgsql(
                &format!("DO {tag}{body}{tag} LANGUAGE plpgsql;"),
                catalog,
            )?,
            PLpgSQLCompileMode::Validate,
        )?,
        body,
        None,
    ))
}

/// Canonical `CREATE FUNCTION` / `CREATE PROCEDURE` text used solely
/// to feed the `PL/pgSQL` parser (parameter DEFAULTs are resolved at
/// call time and intentionally omitted).
pub(super) fn synthesize_create_text(
    def: &CreateFunction,
    body: &str,
    spell_type: &dyn Fn(&str) -> Result<String>,
) -> Result<String> {
    let mut sql = String::new();
    sql.push_str(if def.is_procedure {
        "CREATE PROCEDURE "
    } else {
        "CREATE FUNCTION "
    });
    sql.push_str(&quote_ident(&def.name));
    sql.push('(');
    let mut first = true;
    for p in &def.params {
        if matches!(p.mode, FunctionParamMode::Table) {
            continue;
        }
        if !first {
            sql.push_str(", ");
        }
        first = false;
        match p.mode {
            FunctionParamMode::Out => sql.push_str("OUT "),
            FunctionParamMode::InOut => sql.push_str("INOUT "),
            FunctionParamMode::Variadic => sql.push_str("VARIADIC "),
            FunctionParamMode::In | FunctionParamMode::Table => {}
        }
        if !p.name.is_empty() {
            sql.push_str(&quote_ident(&p.name));
            sql.push(' ');
        }
        sql.push_str(&spell_type(&p.type_name)?);
    }
    sql.push(')');
    match &def.returns {
        FunctionReturns::None => {}
        FunctionReturns::Scalar { type_name } => {
            sql.push_str(" RETURNS ");
            sql.push_str(&spell_type(type_name)?);
        }
        FunctionReturns::SetOf { type_name } => {
            sql.push_str(" RETURNS SETOF ");
            sql.push_str(&spell_type(type_name)?);
        }
        FunctionReturns::Table => {
            sql.push_str(" RETURNS TABLE(");
            let mut first_col = true;
            for p in &def.params {
                if !matches!(p.mode, FunctionParamMode::Table) {
                    continue;
                }
                if !first_col {
                    sql.push_str(", ");
                }
                first_col = false;
                sql.push_str(&quote_ident(&p.name));
                sql.push(' ');
                sql.push_str(&spell_type(&p.type_name)?);
            }
            sql.push(')');
        }
    }
    let tag = fresh_dollar_tag(body);
    sql.push_str(" AS ");
    sql.push_str(&tag);
    sql.push_str(body);
    sql.push_str(&tag);
    sql.push_str(" LANGUAGE plpgsql;");
    Ok(sql)
}

pub(super) fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Dollar-quote tag guaranteed not to collide with the body text.
pub(super) fn fresh_dollar_tag(body: &str) -> String {
    let mut n = 0usize;
    loop {
        let tag = if n == 0 {
            "$$".to_string()
        } else {
            format!("$plpgsql{n}$")
        };
        if !body.contains(&tag) {
            return tag;
        }
        n += 1;
    }
}

pub(super) fn parse_plpgsql_text(text: &str) -> Result<PLpgSQLFunction> {
    lower_plpgsql_json(
        &crate::parser::parse_plpgsql(text, None)?,
        PLpgSQLCompileMode::Validate,
    )
}

fn lower_plpgsql_json(json: &JSONValue, mode: PLpgSQLCompileMode) -> Result<PLpgSQLFunction> {
    crate::parser::without_notices(|| lower_parsed_plpgsql(json, mode))
}

fn lower_parsed_plpgsql(json: &JSONValue, mode: PLpgSQLCompileMode) -> Result<PLpgSQLFunction> {
    let functions = json
        .as_array()
        .ok_or_else(|| SQLError::Internal("PL/pgSQL parse returned no function list".into()))?;
    if functions.len() != 1 {
        return Err(SQLError::Internal(format!(
            "PL/pgSQL parse returned {} functions; expected exactly one",
            functions.len()
        )));
    }
    let function = expect_tag(&functions[0], "PLpgSQL_function", "parsed function")?;
    lower_function(function, mode)
}

// ---------------------------------------------------------------------
// JSON lowering
// ---------------------------------------------------------------------

pub(super) fn lower_function(
    function: &JSONValue,
    mode: PLpgSQLCompileMode,
) -> Result<PLpgSQLFunction> {
    let raw_datums = function
        .get("datums")
        .and_then(JSONValue::as_array)
        .ok_or_else(|| SQLError::Internal("PL/pgSQL function without datums".into()))?;
    let mut datums = Vec::with_capacity(raw_datums.len());
    for raw in raw_datums {
        datums.push(lower_datum(raw, mode)?);
    }
    validate_datums(&datums)?;
    let trigger_datum = |field| -> Result<Option<usize>> {
        let index = super::json_optional_usize(function, field)?;
        if let Some(index) = index {
            super::validate_record_datum(&datums, index, field)?;
        }
        Ok(index)
    };
    let new_datum = trigger_datum("new_varno")?;
    let old_datum = trigger_datum("old_varno")?;
    let found_datum = super::json_validation::variable_slot(function, "found_varno", &datums)?;
    let raw_action = require(function, "action")?;
    let action = expect_tag(raw_action, "PLpgSQL_stmt_block", "function body")?;
    let action = lower_block(action, &datums, mode)?;
    Ok(PLpgSQLFunction {
        compilation: PLpgSQLCompilationIdentity::default(),
        scalar_result_oid: None,
        input_collation: None,
        datums,
        action,
        new_datum,
        old_datum,
        found_datum,
        options: CompileOptions::default(),
        variable_conflict: VariableConflict::default(),
    })
}

/// Attach the resolved declaration and the body's compile options to the lowered syntax.
fn bind_compilation(
    mut function: PLpgSQLFunction,
    body: &str,
    returns: Option<&FunctionReturns>,
) -> PLpgSQLFunction {
    match returns {
        Some(FunctionReturns::Scalar { type_name } | FunctionReturns::SetOf { type_name }) => {
            let oid = crate::catalog::type_metadata::routine_type_oid(type_name);
            function.scalar_result_oid =
                matches!(returns, Some(FunctionReturns::Scalar { .. })).then_some(oid);
        }
        None => {
            function.scalar_result_oid = Some(crate::catalog::type_metadata::pg_type_oid(
                &crate::ColumnType::Void,
            ));
        }
        Some(FunctionReturns::None | FunctionReturns::Table) => {}
    }
    function.options = compile_options(body);
    function.variable_conflict = function.options.variable_conflict.unwrap_or_default();
    function
}

fn has_percent_type_suffix(type_name: &str) -> bool {
    type_name
        .get(type_name.len().saturating_sub("%type".len())..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case("%type"))
}

fn declaration_identifiers(
    datatype: &JSONValue,
    variable_name: &str,
    field: &str,
) -> Result<Vec<String>> {
    let identifiers = require(datatype, field)?.as_array().ok_or_else(|| {
        SQLError::Internal(format!(
            "PL/pgSQL variable `{variable_name}` type metadata `{field}` must be an array"
        ))
    })?;
    identifiers
        .iter()
        .enumerate()
        .map(|(index, identifier)| match identifier.as_str() {
            Some(identifier) if !identifier.is_empty() => Ok(identifier.to_string()),
            _ => Err(SQLError::Internal(format!(
                "PL/pgSQL variable `{variable_name}` type metadata identifier {index} must be a non-empty string"
            ))),
        })
        .collect()
}

fn lower_percent_type_reference(
    datatype: &JSONValue,
    variable_name: &str,
) -> Result<RoutineColumnTypeReference> {
    let identifiers = declaration_identifiers(datatype, variable_name, "typname_identifiers")?;
    match identifiers.as_slice() {
        [relation, column] => Ok(RoutineColumnTypeReference::new(
            None,
            relation.clone(),
            column.clone(),
        )),
        [schema, relation, column] => Ok(RoutineColumnTypeReference::new(
            Some(schema.clone()),
            relation.clone(),
            column.clone(),
        )),
        _ => Err(SQLError::TypeMismatch(format!(
            "PL/pgSQL variable `{variable_name}` %TYPE must identify a relation column"
        ))),
    }
}

fn lower_cursor(
    var: &JSONValue,
    name: &str,
    mode: PLpgSQLCompileMode,
) -> Result<Option<PLpgSQLCursor>> {
    Ok(if let Some(query) = var.get("cursor_explicit_expr") {
        let (query, source_sql) = lower_sourced_statement(query, mode)?;
        Some(PLpgSQLCursor {
            query,
            source_sql: source_sql.into(),
            argument_row: match json_optional_i64(var, "cursor_explicit_argrow")? {
                None | Some(-1) => None,
                Some(index) if index >= 0 => Some(usize::try_from(index).map_err(|_| {
                    SQLError::Internal(format!(
                        "PL/pgSQL cursor `{name}` argument row {index} does not fit this platform"
                    ))
                })?),
                Some(index) => {
                    return Err(SQLError::Internal(format!(
                        "PL/pgSQL cursor `{name}` has invalid argument row {index}"
                    )));
                }
            },
            scroll: lower_cursor_scroll_options(var, "cursor declaration")?,
        })
    } else {
        if var.get("cursor_explicit_argrow").is_some() {
            return Err(SQLError::Internal(format!(
                "PL/pgSQL cursor variable `{name}` has arguments but no query"
            )));
        }
        None
    })
}

pub(super) fn lower_datum(raw: &JSONValue, mode: PLpgSQLCompileMode) -> Result<PLpgSQLDatum> {
    ensure_single_tag(raw, "datum")?;
    if let Some(var) = raw.get("PLpgSQL_var") {
        let name = require_nonempty_str(var, "refname", "variable datum")?;
        let datatype = require(var, "datatype")?;
        let datatype = expect_tag(datatype, "PLpgSQL_type", "variable datatype")?;
        let type_name = normalize_plpgsql_type(&require_nonempty_str(
            datatype,
            "typname",
            "variable datatype",
        )?);
        if type_name.is_empty() {
            return Err(SQLError::Internal(format!(
                "PL/pgSQL variable `{name}` has an empty normalized type"
            )));
        }
        let type_reference = has_percent_type_suffix(&type_name)
            .then(|| lower_percent_type_reference(datatype, &name))
            .transpose()?;
        let collation = if datatype.get("collation_identifiers").is_some() {
            let parts = declaration_identifiers(datatype, &name, "collation_identifiers")?;
            if parts.is_empty() {
                return Err(SQLError::Internal(format!(
                    "PL/pgSQL variable `{name}` has an empty collation name"
                )));
            }
            super::VariableCollation::Declared(
                crate::catalog::collations::expression::qualified_identifier(&parts),
            )
        } else {
            super::VariableCollation::Inherit
        };
        let default = match var.get("default_val") {
            Some(node) => Some(lower_expr(node, mode)?),
            None => None,
        };
        let cursor = lower_cursor(var, &name, mode)?;
        return Ok(PLpgSQLDatum::Var(Box::new(PLpgSQLVar {
            name,
            promise: var
                .get("promise_kind")
                .map(serde::Deserialize::deserialize)
                .transpose()
                .map_err(|error| {
                    SQLError::Internal(format!("invalid PL/pgSQL trigger promise: {error}"))
                })?,
            type_oid: json_optional_i64(datatype, "typoid")?
                .map(|oid| {
                    u32::try_from(oid).map_err(|_| {
                        SQLError::Internal("PL/pgSQL variable has an invalid type OID".into())
                    })
                })
                .transpose()?,
            type_name,
            type_reference,
            collation,
            default,
            constant: json_bool_or_false(var, "isconst")?,
            not_null: json_bool_or_false(var, "notnull")?,
            cursor,
            lineno: json_optional_i64(var, "lineno")?,
        })));
    }
    if let Some(rec) = raw.get("PLpgSQL_rec") {
        let oid = super::require_i64(rec, "rectypeid", "record datum")?;
        let declared_type_oid = u32::try_from(oid)
            .map_err(|_| SQLError::Internal("PL/pgSQL record has an invalid type OID".into()))?;
        return Ok(PLpgSQLDatum::Rec {
            declared_type_oid: (oid
                != crate::catalog::type_metadata::pg_type_oid(&crate::ColumnType::Record))
            .then_some(declared_type_oid),
            name: require_nonempty_str(rec, "refname", "record datum")?,
        });
    }
    if let Some(field) = raw.get("PLpgSQL_recfield") {
        return Ok(PLpgSQLDatum::RecField {
            field: require_nonempty_str(field, "fieldname", "record-field datum")?,
            // libpg_query omits a zero-valued recparentno.
            parent: json_usize_or_zero(field, "recparentno")?,
        });
    }
    if let Some(row) = raw.get("PLpgSQL_row") {
        return Ok(PLpgSQLDatum::Row {
            fields: lower_row_fields(row)?,
        });
    }
    Err(SQLError::Unsupported(format!(
        "PL/pgSQL datum {}",
        json_kind(raw)
    )))
}

pub(super) fn lower_row_fields(row: &JSONValue) -> Result<Vec<PLpgSQLRowField>> {
    let mut out = Vec::new();
    if let Some(fields) = optional_array(row, "fields")? {
        for f in fields {
            // libpg_query's JSON dump omits zero-valued fields, so a
            // missing varno means datum 0.
            out.push(PLpgSQLRowField {
                name: require_nonempty_str(f, "name", "row target field")?,
                varno: json_usize_or_zero(f, "varno")?,
            });
        }
    }
    Ok(out)
}

pub(super) fn validate_datums(datums: &[PLpgSQLDatum]) -> Result<()> {
    for (idx, datum) in datums.iter().enumerate() {
        match datum {
            PLpgSQLDatum::RecField { parent, .. } => {
                let Some(parent_datum) = datums.get(*parent) else {
                    return Err(SQLError::Internal(format!(
                        "PL/pgSQL record-field datum {idx} references missing parent datum {parent}"
                    )));
                };
                if !matches!(parent_datum, PLpgSQLDatum::Rec { .. }) {
                    return Err(SQLError::Internal(format!(
                        "PL/pgSQL record-field datum {idx} parent {parent} is not a record"
                    )));
                }
            }
            PLpgSQLDatum::Row { fields } => {
                if fields.is_empty() {
                    return Err(SQLError::Internal(format!(
                        "PL/pgSQL row datum {idx} has no fields"
                    )));
                }
                for field in fields {
                    validate_assignable_datum(datums, field.varno, "row target field")?;
                }
            }
            PLpgSQLDatum::Var(var) => {
                if let Some(cursor) = &var.cursor {
                    if var.type_name != "refcursor" {
                        return Err(SQLError::Internal(format!(
                            "PL/pgSQL bound cursor `{}` is not a refcursor datum",
                            var.name
                        )));
                    }
                    if let Some(argument_row) = cursor.argument_row {
                        if !matches!(datums.get(argument_row), Some(PLpgSQLDatum::Row { .. })) {
                            return Err(SQLError::Internal(format!(
                                "PL/pgSQL cursor `{}` references invalid argument row {argument_row}",
                                var.name
                            )));
                        }
                    }
                }
            }
            PLpgSQLDatum::Rec { .. } => {}
        }
    }
    Ok(())
}

pub(super) fn normalize_condition(value: String, allow_others: bool) -> Result<String> {
    let lower = value.to_ascii_lowercase();
    if allow_others && lower == "others" {
        return Ok(lower);
    }
    if condition_sqlstate(&lower).is_some() {
        return Ok(lower);
    }
    let upper = value.to_ascii_uppercase();
    if upper.len() == 5
        && upper
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        return Ok(upper);
    }
    Err(SQLError::Internal(format!(
        "unrecognized PL/pgSQL exception condition `{value}`"
    )))
}
