//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lookup of operator OID aliases. Exact input includes both operand positions,
//! with NONE marking an omitted operand. Name-only input rejects ambiguity.

use super::{
    object_name, routine, schemas, CatalogContext, ColumnType, ProductionControl, SQLError,
};
use crate::catalog::{operators::Selection, projection};
use uqa_sql::catalog::temporary_namespace::is_temporary_schema_name;

pub(super) fn resolve(
    context: &CatalogContext<'_>,
    input: &str,
    ty: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<i64, SQLError> {
    let signature;
    let plain;
    let (names, operands) = if matches!(ty, ColumnType::Regoperator) {
        signature = super::routines::require_signature(
            uqa_sql::parse_regoperator_signature_with_control(input, control)?,
            control,
        )?;
        let arguments = signature
            .argument_types
            .as_deref()
            .expect("parsed signature");
        let mut operands = [0; 2];
        for (index, argument) in arguments.iter().enumerate() {
            let oid = match argument {
                None => 0,
                Some(argument) => super::routines::argument_oid(context, argument, control)?,
            };
            if let Some(slot) = operands.get_mut(index) {
                *slot = u32::try_from(oid)
                    .map_err(|_| SQLError::Internal("operator argument type OID".into()))?;
            }
        }
        if arguments.len() != operands.len() {
            let (code, message, hint) = if arguments.len() == 1 {
                (
                    "42P02",
                    "missing argument",
                    "Use NONE to denote the missing argument of a unary operator.",
                )
            } else {
                (
                    "54023",
                    "too many arguments",
                    "Provide two argument types for operator.",
                )
            };
            return Err(SQLError::Diagnostic {
                sqlstate: code.into(),
                message: message.into(),
                detail: None,
                hint: Some(hint.into()),
            });
        }
        (&signature.names, Some(operands))
    } else {
        plain = uqa_sql::parse_regobject_name_with_control(input, control)?
            .ok_or_else(|| routine("42602", format_args!("invalid name syntax"), control))?;
        (&*plain, None)
    };
    match select(context, names, operands, control)? {
        Selection::Unique(oid) => Ok(i64::from(oid)),
        Selection::Missing => Err(routine(
            "42883",
            format_args!("operator does not exist: {input}"),
            control,
        )),
        Selection::Ambiguous => Err(routine(
            "42725",
            format_args!("more than one operator named {input}"),
            control,
        )),
    }
}

pub(in crate::catalog::projection) fn select(
    context: &CatalogContext<'_>,
    names: &[String],
    operands: Option<[u32; 2]>,
    control: &ProductionControl<'_>,
) -> Result<Selection, SQLError> {
    let (schema, local) = object_name(names, control)?;
    let catalog = context.catalog_read_view();
    super::routines::namespace_access(context, &catalog, schema, control)?;
    let path = schemas(context, schema, control)?;
    let namespaces = path
        .iter()
        .filter(|name| schema.is_some() || !is_temporary_schema_name(name))
        .filter(|name| super::namespace_exists(&catalog, name))
        .map(|name| projection::schema_object_oid(&catalog, name));
    catalog
        .operator_catalog()
        .select(namespaces, local, operands, control)
}
