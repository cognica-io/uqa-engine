//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL names and declaration metadata for SERIAL and IDENTITY sequences.
use uqa_core::{RelationIdentity, Value};

pub fn stored_owner_names_current(
    table: &RelationIdentity,
    column: &crate::ast::ColumnDef,
    owner: &crate::ast::AutoIncrementOwner,
) -> bool {
    let table_matches =
        RelationIdentity::parse_reference(&owner.table).is_ok_and(|(schema, name)| {
            schema.is_none_or(|schema| schema == table.schema) && name == table.name
        });
    table_matches && owner.column == column.name
}

pub fn implicit_sequence_data_type(
    column: &crate::ast::ColumnDef,
) -> Result<crate::ast::SequenceDataType, String> {
    match &column.ty {
        crate::ast::ColumnType::SmallInteger => Ok(crate::ast::SequenceDataType::SmallInt),
        crate::ast::ColumnType::Integer => Ok(crate::ast::SequenceDataType::Integer),
        crate::ast::ColumnType::BigInteger => Ok(crate::ast::SequenceDataType::BigInt),
        _ => Err(format!(
            "implicit sequence column `{}` has non-integer type",
            column.name
        )),
    }
}

pub fn choose_implicit_sequence_name<E>(
    table: &RelationIdentity,
    column: &str,
    mut collides: impl FnMut(&RelationIdentity) -> Result<bool, E>,
    invalid_name: impl Fn(String) -> E,
) -> Result<String, E> {
    if table.name.is_empty() || column.is_empty() {
        return Err(invalid_name(
            "implicit sequences require a table and a column name".into(),
        ));
    }
    let name =
        crate::schema::indexes::names::allocate_object_name(&table.name, column, "seq", |name| {
            collides(&RelationIdentity::new(
                table.schema.clone(),
                name.to_owned(),
            ))
            .map(|occupied| !occupied)
        })?;
    Ok(RelationIdentity::new(table.schema.clone(), name).qualified_name())
}

pub fn apply_implicit_sequence_metadata(
    table_name: &str,
    column: &mut crate::ast::ColumnDef,
    sequence: String,
) -> Result<(), String> {
    let auto_increment = column.auto_increment.as_mut().ok_or_else(|| {
        format!(
            "implicit sequence column `{table_name}`.`{}` lost its generation metadata",
            column.name
        )
    })?;
    auto_increment.sequence = Some(sequence.clone());
    let table = RelationIdentity::from_legacy_name(table_name)?;
    let sequence_relation = RelationIdentity::from_legacy_name(&sequence)?;
    auto_increment.owner = Some(crate::ast::AutoIncrementOwner {
        table: RelationIdentity::new(sequence_relation.schema, table.name).qualified_name(),
        column: column.name.clone(),
    });
    if auto_increment.kind == crate::ast::AutoIncrementKind::Serial {
        column.default = Some(sequence_next_value(&sequence));
    }
    Ok(())
}

/// The value a sequence-backed column draws: `nextval` of its sequence, the default `SERIAL` writes and the value of an identity column.
#[must_use]
pub fn sequence_next_value(sequence: &str) -> crate::ast::Expr {
    sequence_next_value_with_control(
        sequence,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("catalog sequence default")
    .into_uncontrolled()
    .expect("ordinary sequence default has no reservation")
}

pub(crate) fn sequence_next_value_with_control(
    sequence: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<crate::ast::Expr>, crate::SQLError> {
    let routine = crate::catalog::builtin_routines::NEXTVAL;
    let output = crate::plan::copy::SyntaxProduction::new(*control);
    let name = control
        .format(format_args!(
            "{}.{}",
            crate::catalog::PG_CATALOG_SCHEMA,
            routine.name
        ))?
        .into_boxed_str(control)?;
    let mut binding = crate::ast::FunctionBinding::builtin_with_oid(
        output.take(name),
        Some(routine.identity().nonzero_oid()),
        None,
    );
    let mut argument_types = output.vector(routine.argument_types.len())?;
    for &oid in routine.argument_types {
        argument_types.push(output.text(crate::catalog::type_metadata::catalog_type_name(oid))?)?;
    }
    binding.argument_types = argument_types.finish()?;
    let mut args = output.vector(1)?;
    args.push(crate::ast::Expr::Literal(Value::Str(
        output.text(sequence)?,
    )))?;
    let expression = crate::ast::Expr::Func {
        order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
        name: output.text(routine.name)?.into(),
        binding: Some(binding),
        args: args.finish()?,
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    };
    output.finish(expression)
}
