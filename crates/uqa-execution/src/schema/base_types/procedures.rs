//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve type I/O by the exact OIDs of its legal input signatures.
//! An overload of another arity cannot mask an exact name in the path.

use super::{error, TypeDeclarationContext};
use crate::catalog::projection;
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{FunctionBody, FunctionVolatility},
    catalog::{
        base_type::{BaseTypeHook, BaseTypeHooks, BaseTypeIO, BaseTypeLayout, TypeProcedure},
        extensions::TypeFunction,
        type_metadata,
    },
    ColumnType, SQLError, SQLNotice,
};

struct Selected {
    procedure: TypeProcedure,
    module: String,
    export: u32,
}

pub(super) fn bind(
    context: &TypeDeclarationContext<'_>,
    type_oid: u32,
    input: &str,
    output: &str,
    receive: Option<&str>,
    send: Option<&str>,
) -> Result<BaseTypeIO, SQLError> {
    let input = select(context, type_oid, TypeFunction::Input, input)?;
    let matching = |operation, name: &str| {
        let selected = select(context, type_oid, operation, name)?;
        if selected.module != input.module || selected.export != input.export {
            return Err(error(
                "42P17",
                format!(
                    "type {} function {name} belongs to a different host type",
                    operation.label()
                ),
            ));
        }
        Ok(selected.procedure)
    };
    Ok(BaseTypeIO {
        input: input.procedure,
        output: matching(TypeFunction::Output, output)?,
        receive: receive
            .map(|name| matching(TypeFunction::Receive, name))
            .transpose()?,
        send: send
            .map(|name| matching(TypeFunction::Send, name))
            .transpose()?,
    })
}

fn lookup(
    context: &TypeDeclarationContext<'_>,
    name: &str,
    label: &str,
    first: i64,
    extra: Option<[i64; 2]>,
) -> Result<u32, SQLError> {
    let (schema, local) = RelationIdentity::parse_reference(name).map_err(SQLError::Internal)?;
    let lookup = |args: &[i64]| {
        projection::routine_oid_for_arguments(&context.catalog, schema.as_deref(), &local, args)
    };
    let short = lookup(&[first])?;
    let long = match extra {
        Some([oid, modifier]) => lookup(&[first, oid, modifier])?,
        None => None,
    };
    let oid = match (short, long) {
        (Some(_), Some(_)) => {
            return Err(error(
                "42725",
                format!("{label} function {name} has multiple matches"),
            ))
        }
        (Some(oid), None) | (None, Some(oid)) => oid,
        (None, None) => {
            let argument = type_name(context, first)?;
            return Err(error(
                "42883",
                format!("function {name}({argument}) does not exist"),
            ));
        }
    };
    u32::try_from(oid)
        .map_err(|_| SQLError::Internal(format!("invalid support function OID {oid}")))
}

fn type_name(context: &TypeDeclarationContext<'_>, oid: i64) -> Result<String, SQLError> {
    let oid =
        u32::try_from(oid).map_err(|_| SQLError::Internal(format!("invalid type OID {oid}")))?;
    context
        .routines
        .definition
        .compilation
        .analysis
        .types
        .format_type_oid(oid)
}

fn require_result(
    context: &TypeDeclarationContext<'_>,
    oid: u32,
    expected: i64,
    label: &str,
    name: &str,
) -> Result<(), SQLError> {
    let catalog = context.catalog.catalog_read_view();
    let routine = catalog.sql_function_by_oid(oid)?;
    let actual = if let Some(routine) = &routine {
        projection::catalog_routine_type_oid(
            &catalog,
            uqa_sql::routines::declaration::result_type_name(&routine.def),
        )
    } else {
        projection::builtin_routine_by_oid(i64::from(oid))
            .ok_or_else(|| SQLError::Internal(format!("missing type support function {oid}")))?
            .return_type
    };
    if actual != expected {
        let expected = type_name(context, expected)?;
        return Err(error(
            "42P17",
            format!("{label} function {name} must return type {expected}"),
        ));
    }
    Ok(())
}

fn select(
    context: &TypeDeclarationContext<'_>,
    type_oid: u32,
    operation: TypeFunction,
    name: &str,
) -> Result<Selected, SQLError> {
    let first = if operation.produces_value() {
        operation.transport_oid()
    } else {
        i64::from(type_oid)
    };
    let expected = if operation.produces_value() {
        i64::from(type_oid)
    } else {
        operation.transport_oid()
    };
    let label = operation.label();
    let description = format!("type {label}");
    let oid = lookup(
        context,
        name,
        &description,
        first,
        operation.input_parameters(),
    )?;
    require_result(context, oid, expected, &description, name)?;
    let catalog = context.catalog.catalog_read_view();
    let routine = catalog.sql_function_by_oid(oid)?;
    let mismatch = || {
        error(
            "42P17",
            format!("type {label} function {name} must select a registered host {label} function"),
        )
    };
    let routine = routine.ok_or_else(mismatch)?;
    let FunctionBody::External(external) = &routine.def.body else {
        return Err(mismatch());
    };
    let registration = context.routines.definition.packages;
    let (export, selected) = registration.selected_external(external)?;
    if operation != selected {
        return Err(mismatch());
    }
    if routine.def.volatility == FunctionVolatility::Volatile {
        context.types.notices.notice(
            SQLNotice::warning(format!(
                "type {label} function {name} should not be volatile"
            ))
            .with_sqlstate("42P17"),
        );
    }
    Ok(Selected {
        procedure: TypeProcedure {
            oid,
            object_id: routine.def.object_id.ok_or_else(mismatch)?,
        },
        module: external.module.clone(),
        export: export.descriptor.id.0.get(),
    })
}

pub(super) fn resolve_hooks(
    context: &TypeDeclarationContext<'_>,
    modifier_input: Option<&str>,
    modifier_output: Option<&str>,
    analyze: Option<&str>,
    subscript: Option<&str>,
    element: Option<&ColumnType>,
    layout: BaseTypeLayout,
) -> Result<BaseTypeHooks, SQLError> {
    let resolve = |name: Option<&str>, kind: BaseTypeHook| -> Result<u32, SQLError> {
        let Some(name) = name else { return Ok(0) };
        let (first, expected) = kind.signature();
        let oid = lookup(context, name, kind.label(), first, None)?;
        require_result(context, oid, expected, kind.label(), name)?;
        Ok(oid)
    };
    let modifier_input = resolve(modifier_input, BaseTypeHook::ModifierInput)?;
    let modifier_output = resolve(modifier_output, BaseTypeHook::ModifierOutput)?;
    let analyze = resolve(analyze, BaseTypeHook::Analyze)?;
    let mut handler = resolve(subscript, BaseTypeHook::Subscript)?;
    if let Some(name) = subscript {
        if i64::from(handler) == type_metadata::ARRAY_SUBSCRIPT_HANDLER {
            return Err(error(
                "42P17",
                format!("user-defined types cannot use subscripting function {name}"),
            ));
        }
    } else if let Some(ty) = element {
        if layout.length <= 0 || layout.by_value || type_metadata::pg_type_len(ty) <= 0 {
            return Err(error(
                "22023",
                "element type cannot be specified without a subscripting function",
            ));
        }
        handler = u32::try_from(type_metadata::RAW_ARRAY_SUBSCRIPT_HANDLER)
            .expect("raw array handler OID");
    }
    let element = element.map_or(Ok(0), |ty| {
        u32::try_from(type_metadata::pg_type_oid(ty))
            .map_err(|_| SQLError::Internal("invalid element type OID".into()))
    })?;
    Ok(BaseTypeHooks {
        modifier_input,
        modifier_output,
        analyze,
        subscript: handler,
        element,
    })
}
