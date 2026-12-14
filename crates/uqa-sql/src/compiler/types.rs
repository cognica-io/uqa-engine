//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Column type and foreign-key constraint lowering helpers.

use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

use pg_query::protobuf::Node;
use pg_query::NodeEnum;

use crate::ast::{ColumnType, IntervalFields};
use crate::error::{Result, SQLError};
use crate::expr::IntegerWidth;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

use super::tree::extract_string;

mod declarations;
mod regtype;
pub use regtype::parse_regtype_name_from_input;
mod object_names;
mod routine_names;
pub(crate) use declarations::compile_retained_type_declaration;
pub(crate) use declarations::compile_retained_type_reference;
pub(super) use declarations::{preserve_column_type, preserve_type_reference};
pub use object_names::parse_regobject_name;
pub use object_names::parse_regobject_name_with_control;
pub use routine_names::parse_regprocedure_name_with_control;

/// Parser-normalized type identity used by `PostgreSQL`'s `regtype` and `regprocedure` input functions. Components retain the parser's distinction between aliases such as unquoted `integer` (normalized to `pg_catalog.int4`) and a quoted type named `"integer"`. Modifier values do not participate in OID lookup; their presence is retained for declaration validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRegtypeName {
    pub names: Vec<String>,
    pub array_dimensions: usize,
    pub has_type_modifiers: bool,
}

/// Parser-normalized routine name and optional exact input-type signature used by `PostgreSQL`'s `regproc` and `regprocedure` input functions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRegprocedureName {
    pub names: Vec<String>,
    pub argument_types: Option<Vec<ParsedRegtypeName>>,
}

const POSTGRES_FUNCTION_MAX_ARGUMENTS: usize = 100;

fn scanner_isspace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

struct CachedTypeName {
    settings: crate::parser::ParserSettings,
    parsed: Option<ParsedRegtypeName>,
}

/// Only parser syntax belongs to this cache. Namespace lookup uses the caller's catalog and search path.
static PARSED_TYPE_NAMES: LazyLock<RwLock<HashMap<Box<str>, CachedTypeName>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
const RETAINED_TYPE_NAMES: usize = 4096;

/// A bound object identity or an explicitly qualified SQL name can depend on an immutable catalog snapshot. Optional retention may decline when the name cannot be classified within the caller's scratch allowance.
pub(crate) fn fixed_type_name_with_control(
    name: &str,
    control: &ProductionControl<'_>,
) -> Result<bool> {
    if crate::catalog::work::inline(crate::ast::UserTypeIdentity::parse_with_type_work(
        name,
        control,
        &mut (),
    ))?
    .is_some()
    {
        return Ok(true);
    }
    let result = crate::parse_regtype_name_with_control(name, control);
    match result {
        Ok(parsed) => Ok(parsed.is_some_and(|name| name.names.len() == 2)),
        Err(error) if error.sqlstate() == Some("57014") => Err(error),
        Err(_) => Ok(false),
    }
}

/// Parse exactly one `PostgreSQL` type-name string without accepting adjacent SQL expressions. `None` is the soft-failure shape used for inputs such as an empty string or `SETOF integer`; lexical and type-name syntax errors are retained for the caller.
pub fn parse_regtype_name(input: &str) -> Result<Option<ParsedRegtypeName>> {
    parse_regtype_name_with_control(input, &ProductionControl::uncontrolled()).map(|parsed| {
        parsed.map(|parsed| {
            parsed
                .into_uncontrolled()
                .expect("ordinary type-name parsing")
        })
    })
}

/// Copy a previously parsed name or project a parser-owned result into admitted SQL metadata. The process cache keeps its existing independent ownership; a new request-owned projection is not retained in that global cache.
pub fn parse_regtype_name_with_control(
    input: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ParsedRegtypeName>>> {
    control.check()?;
    let Some(settings) = crate::parser::silent_settings() else {
        return parse_regtype_name_text_with_control(input, control);
    };
    if let Ok(names) = PARSED_TYPE_NAMES.read() {
        if let Some(cached) = names
            .get(input)
            .filter(|cached| cached.settings == settings)
        {
            return cached
                .parsed
                .as_ref()
                .map(|parsed| {
                    let mut names = ProductionVec::new(*control);
                    names.reserve(parsed.names.len())?;
                    for name in &parsed.names {
                        names.push_produced(control.copy_text(name)?)?;
                    }
                    let (names, memory) = names.finish()?.into_parts();
                    Ok(control.finish(
                        ParsedRegtypeName {
                            names,
                            array_dimensions: parsed.array_dimensions,
                            has_type_modifiers: parsed.has_type_modifiers,
                        },
                        memory,
                    )?)
                })
                .transpose();
        }
    }
    let parsed = parse_regtype_name_text_with_control(input, control)?;
    if control.budget().is_none() {
        if let Ok(mut names) = PARSED_TYPE_NAMES.write() {
            if names.len() >= RETAINED_TYPE_NAMES {
                names.clear();
            }
            names.insert(
                input.into(),
                CachedTypeName {
                    settings,
                    parsed: parsed.as_deref().cloned(),
                },
            );
        }
    }
    Ok(parsed)
}

fn parse_regtype_name_text_with_control(
    input: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ParsedRegtypeName>>> {
    crate::catalog::work::inline(regtype::parse(input, control, &mut ()))
}

/// Parse one routine-name string with either an omitted signature (`regproc`) or an exact signature (`regprocedure`). The caller owns the soft-error and cross-database policy because the two SQL input functions intentionally differ from ordinary DDL.
pub fn parse_regprocedure_name(input: &str) -> Result<Option<ParsedRegprocedureName>> {
    parse_regprocedure_name_with_control(input, &ProductionControl::uncontrolled()).map(|parsed| {
        parsed.map(|parsed| {
            parsed
                .into_uncontrolled()
                .expect("ordinary routine identity parsing")
        })
    })
}

pub(super) fn compile_foreign_key_action(raw: &str) -> Result<crate::ast::ForeignKeyAction> {
    use crate::ast::ForeignKeyAction;
    match raw.as_bytes().first().copied() {
        None | Some(0) | Some(b'a') => Ok(ForeignKeyAction::NoAction),
        Some(b'r') => Ok(ForeignKeyAction::Restrict),
        Some(b'c') => Ok(ForeignKeyAction::Cascade),
        Some(b'n') => Ok(ForeignKeyAction::SetNull),
        Some(b'd') => Ok(ForeignKeyAction::SetDefault),
        Some(other) => Err(SQLError::Unsupported(format!(
            "unsupported FOREIGN KEY action byte {other:?}"
        ))),
    }
}

pub(super) fn compile_foreign_key_match(raw: &str) -> Result<crate::ast::ForeignKeyMatch> {
    use crate::ast::ForeignKeyMatch;
    match raw.as_bytes().first().copied() {
        None | Some(0) | Some(b's') => Ok(ForeignKeyMatch::Simple),
        Some(b'f') => Ok(ForeignKeyMatch::Full),
        Some(b'p') => Err(SQLError::Unsupported(
            "FOREIGN KEY MATCH PARTIAL is not implemented by PostgreSQL".into(),
        )),
        Some(other) => Err(SQLError::Unsupported(format!(
            "unsupported FOREIGN KEY match byte {other:?}"
        ))),
    }
}

pub(super) fn validate_foreign_key_set_columns(
    local_columns: &[String],
    set_columns: &[String],
    raw_delete_action: &str,
) -> Result<()> {
    if set_columns.is_empty() {
        return Ok(());
    }
    let action = compile_foreign_key_action(raw_delete_action)?;
    if !matches!(
        action,
        crate::ast::ForeignKeyAction::SetNull | crate::ast::ForeignKeyAction::SetDefault
    ) {
        return Err(SQLError::Unsupported(
            "FOREIGN KEY column lists are only valid for ON DELETE SET NULL/DEFAULT".into(),
        ));
    }
    for col in set_columns {
        if !local_columns.iter().any(|local| local == col) {
            return Err(SQLError::Unsupported(format!(
                "FOREIGN KEY SET column `{col}` is not part of the local key"
            )));
        }
    }
    Ok(())
}

/// `PostgreSQL` expands SERIAL only for a single unqualified column type without %TYPE.
pub(super) fn serial_column_type(ty: &pg_query::protobuf::TypeName) -> Option<ColumnType> {
    let [node] = ty.names.as_slice() else {
        return None;
    };
    let Some(NodeEnum::String(name)) = node.node.as_ref() else {
        return None;
    };
    if ty.pct_type {
        return None;
    }
    match name.sval.as_str() {
        "smallserial" | "serial2" => Some(ColumnType::SmallInteger),
        "serial" | "serial4" => Some(ColumnType::Integer),
        "bigserial" | "serial8" => Some(ColumnType::BigInteger),
        _ => None,
    }
}

pub(super) fn compile_type_name(col: &pg_query::protobuf::ColumnDef) -> Result<ColumnType> {
    let Some(type_name) = col.type_name.as_ref() else {
        return Err(SQLError::Internal(format!(
            "column `{}` has no type",
            col.colname
        )));
    };
    preserve_column_type(type_name, &col.colname)
}

pub(super) fn compile_column_type(
    type_name: &pg_query::protobuf::TypeName,
    context: &str,
) -> Result<ColumnType> {
    if let Some(base) = serial_column_type(type_name) {
        if !type_name.typmods.is_empty() {
            base.validate_type_modifier(
                base.regtype_name(),
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )?;
        }
        return Ok(with_array_bounds(type_name, base));
    }
    compile_pg_type_reference(type_name, context)
}

pub(super) fn compile_pg_type_name(
    type_name: &pg_query::protobuf::TypeName,
    column_name: &str,
) -> Result<ColumnType> {
    Ok(compile_modified_type(type_name, column_name)?.0)
}

#[expect(
    clippy::too_many_lines,
    reason = "ordered PostgreSQL lowering preserves syntax and error precedence"
)]
fn compile_modified_type(
    type_name: &pg_query::protobuf::TypeName,
    column_name: &str,
) -> Result<(ColumnType, Vec<i64>)> {
    let names = type_name
        .names
        .iter()
        .map(extract_string)
        .collect::<Result<Vec<_>>>()?;
    let (local, qualifier) = names.split_last().ok_or_else(|| {
        SQLError::Internal(format!(
            "type name for `{column_name}` has no name components"
        ))
    })?;
    let builtin = qualifier.is_empty() || matches!(qualifier, [schema] if schema == "pg_catalog");
    let modifiers;
    let base = if let Some(ty) =
        crate::catalog::type_metadata::builtin_scalar_type_by_name(local).filter(|_| builtin)
    {
        if !type_name.typmods.is_empty() {
            ty.validate_type_modifier(
                super::routines::written_type_name(type_name)?,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )?;
        }
        modifiers = integer_modifiers(&type_name.typmods, ty)?;
        match ty {
            ColumnType::Bit(_) | ColumnType::VarBit(_) => {
                use crate::expr::bit_string::BitStringKind;
                let kind = if matches!(ty, ColumnType::Bit(_)) {
                    BitStringKind::Fixed
                } else {
                    BitStringKind::Varying
                };
                if modifiers.len() > 1 {
                    return Err(SQLError::Routine {
                        sqlstate: "22023".into(),
                        message: "invalid type modifier".into(),
                    });
                }
                let length = modifiers
                    .first()
                    .map(|&n| kind.validate_length(n))
                    .transpose()?;
                // The BIT keyword supplies length one in the parser; quoted/catalog bit retains the absent modifier.
                Ok(if matches!(kind, BitStringKind::Fixed) {
                    ColumnType::Bit(length)
                } else {
                    ColumnType::VarBit(length)
                })
            }
            ColumnType::Varchar(_) => {
                if modifiers.len() > 1 {
                    return Err(SQLError::TypeMismatch(format!(
                        "CHARACTER VARYING accepts at most one length modifier, got {}",
                        modifiers.len()
                    )));
                }
                let length = modifiers
                    .first()
                    .map(|&n| expect_positive_character_length(n, "varchar"))
                    .transpose()?;
                Ok(ColumnType::Varchar(length))
            }
            ColumnType::Bpchar => {
                if modifiers.len() > 1 {
                    return Err(SQLError::TypeMismatch(format!(
                        "CHARACTER accepts at most one length modifier, got {}",
                        modifiers.len()
                    )));
                }
                let length = modifiers
                    .first()
                    .map(|&n| expect_positive_character_length(n, "bpchar"))
                    .transpose()?;
                // The parser supplies length one for CHAR/CHARACTER; the catalog name without a modifier is unconstrained.
                Ok(match length {
                    Some(length) => ColumnType::Character(length),
                    None => ColumnType::Bpchar,
                })
            }
            ColumnType::Numeric { .. } => {
                if modifiers.len() > 2 {
                    return Err(SQLError::Routine {
                        sqlstate: "22023".into(),
                        message: "invalid NUMERIC type modifier".into(),
                    });
                }
                let mut typmods_iter = modifiers.iter().copied();
                let precision = typmods_iter
                    .next()
                    .map(|value| {
                        if !(1..=1000).contains(&value) {
                            return Err(SQLError::Routine {
                                sqlstate: "22023".into(),
                                message: format!(
                                    "NUMERIC precision {value} must be between 1 and 1000"
                                ),
                            });
                        }
                        Ok(value as u32)
                    })
                    .transpose()?;
                let scale = typmods_iter
                    .next()
                    .map(|value| {
                        if !(-1000..=1000).contains(&value) {
                            return Err(SQLError::Routine {
                                sqlstate: "22023".into(),
                                message: format!(
                                    "NUMERIC scale {value} must be between -1000 and 1000"
                                ),
                            });
                        }
                        Ok(value as i32)
                    })
                    .transpose()?;
                // PostgreSQL semantics: NUMERIC(precision) without an
                // explicit scale defaults to scale=0, rounding to integers.
                let scale = scale.or(precision.map(|_| 0));
                Ok(ColumnType::Numeric { precision, scale })
            }
            ColumnType::Interval => {
                let fields = modifiers.first().copied().unwrap_or(32767);
                let fields = IntervalFields::from_modifier_mask(fields)
                    .ok_or_else(|| SQLError::TypeMismatch("invalid interval fields".into()))?;
                let precision = modifiers.get(1).copied();
                ColumnType::with_interval_modifiers(fields, precision)
            }
            ColumnType::Vector(_) | ColumnType::Tensor(_) => {
                let label = local.to_ascii_uppercase();
                let &[raw_dim] = modifiers.as_slice() else {
                    return Err(SQLError::Unsupported(format!(
                        "{label} requires exactly one dimension"
                    )));
                };
                let dim = u32::try_from(raw_dim).map_err(|_| {
                    SQLError::TypeMismatch(format!(
                        "{label} dimension must be between 1 and {}, got {raw_dim}",
                        u32::MAX
                    ))
                })?;
                if dim == 0 {
                    return Err(SQLError::TypeMismatch(format!(
                        "{label} dimension must be greater than zero"
                    )));
                }
                Ok(if matches!(ty, ColumnType::Vector(_)) {
                    ColumnType::Vector(dim)
                } else {
                    ColumnType::Tensor(dim)
                })
            }
            ColumnType::Time
            | ColumnType::TimeTz
            | ColumnType::Timestamp
            | ColumnType::TimestampTz => {
                if modifiers.len() > 1 {
                    return Err(SQLError::TypeMismatch(
                        "invalid temporal type modifier".into(),
                    ));
                }
                ty.clone()
                    .with_temporal_precision(modifiers.first().copied())
            }
            other => Ok(other.clone()),
        }
    } else {
        return Ok((
            with_array_bounds(type_name, compile_named_type(&names, type_name)?),
            Vec::new(),
        ));
    }?;
    if !type_name.array_bounds.is_empty()
        && crate::catalog::type_metadata::pg_type_array_oid(&base) == 0
    {
        return Err(SQLError::Routine {
            sqlstate: "42704".into(),
            message: format!(
                "type \"{}\" does not exist",
                super::routines::written_type_name(type_name)?
            ),
        });
    }
    Ok((with_array_bounds(type_name, base), modifiers))
}

fn with_array_bounds(type_name: &pg_query::protobuf::TypeName, base: ColumnType) -> ColumnType {
    type_name
        .array_bounds
        .iter()
        .fold(base, |element, _| ColumnType::Array(Box::new(element)))
}

/// The grammar qualifies keyword types such as INTEGER. An unqualified identifier, even one present in `pg_catalog`, needs the declaration's search path.
pub(super) fn compile_pg_type_reference(
    type_name: &pg_query::protobuf::TypeName,
    context: &str,
) -> Result<ColumnType> {
    if let [node] = type_name.names.as_slice() {
        let name = extract_string(node)?;
        return Ok(with_array_bounds(
            type_name,
            compile_named_type(&[name], type_name)?,
        ));
    }
    compile_pg_type_name(type_name, context)
}

pub(super) enum TypeReference<'a> {
    Cast,
    RecordColumn(&'a str),
}

/// A record column retains its declared dimensions. A cast selects a single array type for all dimensions and gets its shape from the value.
pub(super) fn compile_type_reference_name(
    type_name: &pg_query::protobuf::TypeName,
    reference: TypeReference<'_>,
) -> Result<String> {
    let (context, dimensions) = match reference {
        TypeReference::Cast => ("cast", usize::from(!type_name.array_bounds.is_empty())),
        TypeReference::RecordColumn(column) => (column, type_name.array_bounds.len()),
    };
    let names = super::tree::extract_strings(&type_name.names)?;
    if names.is_empty() {
        return Err(SQLError::Internal(format!(
            "type reference for `{context}` has no name components"
        )));
    }
    // Parser-selected namespaces and identifier case are binding inputs, including keyword aliases already qualified by PostgreSQL's grammar.
    let mut ty = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            if index > 0 && names.first().is_some_and(|name| name == "pg_catalog") {
                format!("\"{}\"", name.replace('"', "\"\""))
            } else {
                crate::expr::quote_ident(name)
            }
        })
        .collect::<Vec<_>>()
        .join(".");
    if !type_name.typmods.is_empty() {
        if matches!(names.as_slice(), [schema, _] if schema == "pg_catalog") {
            let (_, modifiers) = compile_modified_type(type_name, context)?;
            if modifiers.is_empty() {
                append_modifiers(&mut ty, &type_name.typmods)?;
            } else {
                ty.push('(');
                ty.push_str(
                    &modifiers
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(","),
                );
                ty.push(')');
            }
        } else {
            append_modifiers(&mut ty, &type_name.typmods)?;
        }
    }
    for _ in 0..dimensions {
        ty.push_str("[]");
    }
    Ok(ty)
}

fn compile_named_type(
    names: &[String],
    type_name: &pg_query::protobuf::TypeName,
) -> Result<ColumnType> {
    let mut name = names
        .iter()
        .map(|name| format!("\"{}\"", name.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(".");
    append_modifiers(&mut name, &type_name.typmods)?;
    Ok(ColumnType::Named(name))
}

fn expect_positive_character_length(length: i64, type_name: &str) -> Result<u32> {
    u32::try_from(length)
        .ok()
        .filter(|length| *length > 0)
        .ok_or_else(|| SQLError::Routine {
            sqlstate: "22023".into(),
            message: format!("length for type {type_name} must be at least 1"),
        })
}

/// A malformed expression takes precedence over any error from the type's integer input.
fn integer_modifiers(nodes: &[Node], ty: &ColumnType) -> Result<Vec<i64>> {
    use pg_query::protobuf::a_const::Val;
    let width = match ty {
        ColumnType::Vector(_) | ColumnType::Tensor(_) => IntegerWidth::BigInt,
        _ => IntegerWidth::Integer,
    };
    let mut modifiers = Vec::with_capacity(nodes.len());
    let mut first_error = None;
    let invalid = || SQLError::Routine {
        sqlstate: "42601".into(),
        message: "type modifiers must be simple constants or identifiers".into(),
    };
    for node in nodes {
        let text = match node.node.as_ref() {
            Some(NodeEnum::AConst(constant)) => match constant.val.as_ref() {
                Some(Val::Ival(value)) => {
                    modifiers.push(i64::from(value.ival));
                    continue;
                }
                Some(Val::Fval(value)) => &value.fval,
                Some(Val::Sval(value)) => &value.sval,
                _ => return Err(invalid()),
            },
            Some(NodeEnum::ColumnRef(column)) => match column.fields.as_slice() {
                [Node {
                    node: Some(NodeEnum::String(value)),
                }] => &value.sval,
                _ => return Err(invalid()),
            },
            _ => return Err(invalid()),
        };
        match crate::expr::integer_from_text(text, width) {
            Ok(value) => modifiers.push(value),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    first_error.map_or(Ok(modifiers), Err)
}

fn append_modifiers(name: &mut String, modifiers: &[Node]) -> Result<()> {
    if modifiers.is_empty() {
        return Ok(());
    }
    name.push('(');
    for (i, modifier) in modifiers.iter().enumerate() {
        if i != 0 {
            name.push(',');
        }
        name.push_str(&declarations::modifier_sql(modifier)?);
    }
    name.push(')');
    Ok(())
}

#[cfg(test)]
mod tests;
