//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve signatures by input type OID. OUT parameters do not select overloads.
use super::{
    input, quote_ident, regtypes, CatalogContext, Identity, ObjectAddress, ProductionControl,
    SQLError, PROCEDURE_CLASS,
};
use uqa_sql::catalog::builtin_routines::bootstrap_routine_by_oid;

#[derive(PartialEq, Eq)]
pub(super) enum Kind {
    Function,
    Aggregate,
    Procedure,
}

impl Kind {
    fn label(&self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Aggregate => "aggregate",
            Self::Procedure => "procedure",
        }
    }
    fn at(context: &CatalogContext<'_>, oid: u32) -> Result<Self, SQLError> {
        if let Some(row) = bootstrap_routine_by_oid(i64::from(oid)) {
            return Ok(match row.kind {
                "a" => Self::Aggregate,
                "p" => Self::Procedure,
                _ => Self::Function,
            });
        }
        let view = context.catalog_read_view();
        if view
            .sql_function_by_oid(oid)?
            .is_some_and(|routine| routine.def.is_procedure)
        {
            return Ok(Self::Procedure);
        }
        Ok(Self::Function)
    }
}

pub(super) fn identify(
    context: &CatalogContext<'_>,
    oid: u32,
) -> Result<(&'static str, Option<Identity>), SQLError> {
    let Some((schema, name, arguments)) = regtypes::routine_identity(context, oid)? else {
        return Ok(("routine", None));
    };
    let identity = format!(
        "{}.{}({})",
        quote_ident(&schema),
        quote_ident(&name),
        arguments.join(",")
    );
    Ok((
        Kind::at(context, oid)?.label(),
        Some(Identity {
            schema: Some(schema.clone()),
            name: None,
            identity,
            names: vec![schema, name],
            arguments,
        }),
    ))
}

pub(super) fn lookup(
    context: &CatalogContext<'_>,
    expected: Kind,
    names: &[String],
    args: &[String],
    control: &ProductionControl<'_>,
) -> Result<ObjectAddress, SQLError> {
    let (schema, local) = input::object_name(names, control)?;
    let types = args
        .iter()
        .map(|input| super::type_oid(context, input, control).map(i64::from))
        .collect::<Result<Vec<_>, _>>()?;
    let resolution = context
        .session
        .relation_name_resolution_with_control(control)?;
    let schema = input::namespaced::explicit_schema(
        &context.catalog_read_view(),
        &resolution,
        schema,
        false,
        control,
    )?;
    let oid = regtypes::routine_oid_for_arguments(context, schema, local, &types)?
        .map(super::super::catalog_oid)
        .transpose()?;
    let actual = oid.map(|id| Kind::at(context, id)).transpose()?;
    if let Some(id) = oid.filter(|_| {
        actual.as_ref() == Some(&expected)
            || expected == Kind::Function && actual == Some(Kind::Aggregate)
    }) {
        return Ok(ObjectAddress::whole(PROCEDURE_CLASS, id));
    }
    let display = types
        .into_iter()
        .map(|id| super::type_label(context, id))
        .collect::<Result<Vec<_>, _>>()?;
    let signature = format!("{}({})", names.join("."), display.join(", "));
    let kind = expected.label();
    if oid.is_some() {
        let article = if expected == Kind::Aggregate {
            "an"
        } else {
            "a"
        };
        Err(SQLError::Routine {
            sqlstate: "42809".into(),
            message: format!("{signature} is not {article} {kind}"),
        })
    } else {
        Err(SQLError::Routine {
            sqlstate: "42883".into(),
            message: format!("{kind} {signature} does not exist"),
        })
    }
}
