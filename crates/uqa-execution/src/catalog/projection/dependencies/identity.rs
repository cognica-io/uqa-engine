//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL identification and lookup use one snapshot and the catalog's typed object addresses.

mod relations;
mod routines;

use super::{
    super::{
        catalog_array, record_value,
        regtypes::{self, input},
    },
    CatalogContext, CatalogObjects, ObjectAddress, SQLError,
};
use crate::catalog::operators::{self, Selection};
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::{
    ast::OperatorName,
    catalog::{
        dependencies::{
            NAMESPACE_CLASS, OPERATOR_CLASS, PROCEDURE_CLASS, RELATION_CLASS, TYPE_CLASS,
        },
        operators::OperatorRow,
        record_function::CatalogRecord,
    },
    expr::quote_ident,
};

pub(crate) fn object_record(
    context: &CatalogContext<'_>,
    op: CatalogRecord,
    invocation: Option<&uqa_sql::ast::RoutineInvocationBinding>,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Value, SQLError> {
    if args.iter().any(|v| matches!(v, Value::Null)) {
        return Ok(Value::Null);
    }
    let ordered = crate::catalog::arguments::ordered(
        op.entry(),
        op.default_arguments(),
        invocation,
        args.iter(),
    )?;
    let args = ordered.as_slice();
    let fields = match op {
        CatalogRecord::GetObjectAddress => {
            let [Value::Str(kind), names, arguments] = args else {
                return Err(SQLError::Internal("invalid object address inputs".into()));
            };
            let object = lookup(context, kind, names, arguments, control)?;
            vec![
                Value::Int(object.class_id.into()),
                Value::Int(object.object_id.into()),
                Value::Int(object.sub_id.into()),
            ]
        }
        CatalogRecord::IdentifyObject | CatalogRecord::IdentifyObjectAsAddress => {
            let Some(object) = super::supplied_address(args)? else {
                return Ok(Value::Null);
            };
            let dependencies = regtypes::catalog_dependencies(context)?;
            let (kind, identified) = identify(context, &dependencies.objects, object)?;
            fields(kind, identified, op)?
        }
        _ => {
            return Err(SQLError::Internal(
                "expected object address operation".into(),
            ))
        }
    };
    Ok(record_value(op, Some(fields)))
}

struct Identity {
    schema: Option<String>,
    name: Option<String>,
    identity: String,
    names: Vec<String>,
    arguments: Vec<String>,
}

fn text_array(strings: Vec<String>) -> Result<Value, SQLError> {
    catalog_array(
        strings.into_iter().map(Value::Str).collect(),
        "object address",
    )
}

fn fields(kind: &str, value: Option<Identity>, op: CatalogRecord) -> Result<Vec<Value>, SQLError> {
    let kind = Value::Str(kind.into());
    let Some(value) = value else {
        let mut cells = vec![kind];
        cells.resize(op.output_names().len(), Value::Null);
        return Ok(cells);
    };
    if op == CatalogRecord::IdentifyObjectAsAddress {
        Ok(vec![
            kind,
            text_array(value.names)?,
            text_array(value.arguments)?,
        ])
    } else {
        let identifier = |name: String| Value::Str(quote_ident(&name));
        Ok(vec![
            kind,
            value.schema.map_or(Value::Null, identifier),
            value.name.map_or(Value::Null, identifier),
            Value::Str(value.identity),
        ])
    }
}

pub(super) fn operator_signature(
    name: &str,
    row: OperatorRow<'_>,
    mut spell: impl FnMut(u32) -> Result<String, SQLError>,
) -> Result<(String, Vec<String>), SQLError> {
    let mut arguments = Vec::new();
    let mut operand = |oid| {
        if oid == 0 {
            return Ok::<_, SQLError>("NONE".to_owned());
        }
        let value = spell(oid)?;
        arguments.push(value.clone());
        Ok(value)
    };
    let signature = format!("{name}({},{})", operand(row.left)?, operand(row.right)?);
    Ok((signature, arguments))
}

fn identify(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    address: ObjectAddress,
) -> Result<(&'static str, Option<Identity>), SQLError> {
    let oid = address.object_id;
    match address.class_id {
        RELATION_CLASS => relations::identify(objects, address),
        PROCEDURE_CLASS => routines::identify(context, oid),
        OPERATOR_CLASS => {
            let catalog = context.catalog_read_view();
            let Some(row) = catalog.operator_by_oid(oid) else {
                return Ok(("operator", None));
            };
            let namespace = objects
                .namespace_name(super::catalog_oid(row.namespace)?)
                .ok_or_else(|| SQLError::Internal("missing operator namespace".into()))?;
            let name = format!("{}.{}", quote_ident(namespace), row.name);
            let (identity, arguments) = operator_signature(&name, row, |operand| {
                regtypes::identity_type(context, operand)
            })?;
            Ok((
                "operator",
                Some(Identity {
                    schema: Some(namespace.into()),
                    name: None,
                    identity,
                    names: vec![namespace.into(), row.name.into()],
                    arguments,
                }),
            ))
        }
        TYPE_CLASS => Ok((
            "type",
            regtypes::type_identity(context, oid)?.map(|(schema, name, identity)| Identity {
                schema: Some(schema),
                name: Some(name),
                names: vec![identity.clone()],
                identity,
                arguments: Vec::new(),
            }),
        )),
        NAMESPACE_CLASS => Ok((
            "schema",
            objects.namespace_name(oid).map(|name| Identity {
                schema: None,
                name: Some(name.into()),
                identity: quote_ident(name),
                names: vec![name.into()],
                arguments: Vec::new(),
            }),
        )),
        class => Err(SQLError::Routine {
            sqlstate: "XX000".into(),
            message: format!("unsupported object class: {class}"),
        }),
    }
}

fn invalid(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message: message.into(),
    }
}

fn elements(array: &Value, control: &ProductionControl<'_>) -> Result<Vec<String>, SQLError> {
    let array = array
        .array_view()
        .ok_or_else(|| SQLError::Internal("expected text array".into()))?;
    array
        .elements()
        .iter()
        .map(|item| {
            control.check()?;
            match item {
                Value::Str(value) => Ok(value.clone()),
                Value::Null => Err(invalid("name or argument lists may not contain nulls")),
                _ => Err(SQLError::Internal("expected text input".into())),
            }
        })
        .collect()
}

fn type_oid(
    context: &CatalogContext<'_>,
    s: &str,
    control: &ProductionControl<'_>,
) -> Result<u32, SQLError> {
    super::catalog_oid(input::resolve_type(context, s, control)?)
}

fn type_label(context: &CatalogContext<'_>, oid: i64) -> Result<String, SQLError> {
    regtypes::format_type_object(context, oid)
        .map_err(SQLError::Internal)
        .map(|name| name.unwrap_or_else(|| oid.to_string()))
}

fn lookup(
    context: &CatalogContext<'_>,
    kind: &str,
    names: &Value,
    args: &Value,
    control: &ProductionControl<'_>,
) -> Result<ObjectAddress, SQLError> {
    let names = elements(names, control)?;
    let args = elements(args, control)?;
    if names.is_empty() {
        return Err(invalid("name list length must be at least 1"));
    }
    match kind {
        "operator" => {
            let [left, right] = args.as_slice() else {
                return Err(invalid("argument list length must be exactly 2"));
            };
            let operands = [
                type_oid(context, left, control)?,
                type_oid(context, right, control)?,
            ];
            match input::select_operator(context, &names, Some(operands), control)? {
                Selection::Unique(oid) => Ok(ObjectAddress::whole(OPERATOR_CLASS, oid)),
                Selection::Missing => {
                    let (schema, symbol) = input::object_name(&names, control)?;
                    let name = OperatorName {
                        schema: schema.map(str::to_owned),
                        symbol: symbol.into(),
                    };
                    Err(operators::missing_signature(
                        &name,
                        Some(&type_label(context, operands[0].into())?),
                        &type_label(context, operands[1].into())?,
                    ))
                }
                Selection::Ambiguous => Err(SQLError::Internal(
                    "ambiguous exact operator signature".into(),
                )),
            }
        }
        "function" => routines::lookup(context, routines::Kind::Function, &names, &args, control),
        "procedure" => routines::lookup(context, routines::Kind::Procedure, &names, &args, control),
        "aggregate" => routines::lookup(context, routines::Kind::Aggregate, &names, &args, control),
        "type" => {
            let [name] = names.as_slice() else {
                return Err(invalid("name list length must be exactly 1"));
            };
            Ok(ObjectAddress::whole(
                TYPE_CLASS,
                type_oid(context, name, control)?,
            ))
        }
        "schema" => {
            let [name] = names.as_slice() else {
                return Err(invalid("name list length must be exactly 1"));
            };
            let dependencies = regtypes::catalog_dependencies(context)?;
            let oid =
                dependencies
                    .objects
                    .namespace_oid(name)
                    .ok_or_else(|| SQLError::Routine {
                        sqlstate: "3F000".into(),
                        message: format!("schema \"{name}\" does not exist"),
                    })?;
            Ok(ObjectAddress::whole(NAMESPACE_CLASS, oid))
        }
        _ => relations::lookup(context, kind, &names, control),
    }
}
