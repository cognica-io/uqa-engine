//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Composite type declarations.

use pg_query::protobuf::{AlterTableStmt, AlterTableType, ColumnDef, CompositeTypeStmt};
use pg_query::NodeEnum;

use super::{domains::qualified_name, names::range_var_name, Result, SQLError};
use crate::ast::{
    AlterTypeObject, AlterTypeObjectAction, CompositeAttributeAddition,
    CompositeAttributeDefinition, CompositeAttributeRemoval, CreateCompositeType, Statement,
    TypeObjectKind,
};

pub(super) fn compile_attribute_rename(
    statement: &pg_query::protobuf::RenameStmt,
    name: String,
) -> Statement {
    Statement::AlterTypeObject(AlterTypeObject {
        kind: TypeObjectKind::Type,
        name,
        action: AlterTypeObjectAction::RenameAttribute {
            from: statement.subname.clone(),
            to: statement.newname.clone(),
        },
    })
}

pub(super) fn compile_composite_attributes(statement: &AlterTableStmt) -> Result<Statement> {
    let relation = statement
        .relation
        .as_ref()
        .ok_or_else(|| SQLError::Internal("composite attribute change has no relation".into()))?;
    let mut attributes = Vec::new();
    let mut removals = Vec::new();
    let mut type_changes = Vec::new();
    for node in &statement.cmds {
        let Some(NodeEnum::AlterTableCmd(command)) = node.node.as_ref() else {
            return Err(SQLError::Internal(
                "composite attribute change has no command".into(),
            ));
        };
        if command.subtype() == AlterTableType::AtDropColumn {
            removals.push(CompositeAttributeRemoval {
                name: command.name.clone(),
                if_exists: command.missing_ok,
                cascade: command.behavior() == pg_query::protobuf::DropBehavior::DropCascade,
            });
            continue;
        }
        if !matches!(
            command.subtype(),
            AlterTableType::AtAddColumn | AlterTableType::AtAlterColumnType
        ) {
            return Err(SQLError::Unsupported(format!(
                "ALTER TYPE attribute action {:?} is not supported",
                command.subtype()
            )));
        }
        let Some(NodeEnum::ColumnDef(column)) =
            command.def.as_ref().and_then(|node| node.node.as_ref())
        else {
            return Err(SQLError::Internal(
                "composite attribute change has no declaration".into(),
            ));
        };
        if command.subtype() == AlterTableType::AtAlterColumnType {
            let mut column = column.clone();
            column.colname.clone_from(&command.name);
            type_changes.push(compile_attribute(
                &column,
                super::types::preserve_type_reference,
            )?);
            continue;
        }
        let declaration = super::tree::compile_column_declaration(column)?;
        let attribute = compile_attribute(column, super::types::preserve_column_type)?;
        attributes.push(CompositeAttributeAddition {
            attribute,
            declaration,
        });
    }
    Ok(Statement::AlterTypeObject(AlterTypeObject {
        kind: TypeObjectKind::Type,
        name: range_var_name(relation)?,
        action: if removals.is_empty() && type_changes.is_empty() {
            AlterTypeObjectAction::AddAttributes(attributes)
        } else {
            AlterTypeObjectAction::AlterAttributes {
                removals,
                type_changes,
                additions: attributes,
            }
        },
    }))
}

fn compile_attribute(
    column: &ColumnDef,
    preserve: fn(&pg_query::protobuf::TypeName, &str) -> Result<crate::ColumnType>,
) -> Result<CompositeAttributeDefinition> {
    let type_name = column
        .type_name
        .as_ref()
        .ok_or_else(|| SQLError::Internal(format!("attribute `{}` has no type", column.colname)))?;
    Ok(CompositeAttributeDefinition {
        name: column.colname.clone(),
        ty: preserve(type_name, &column.colname)?,
        collation: column
            .coll_clause
            .as_ref()
            .map(|clause| qualified_name(&clause.collname))
            .transpose()?,
        setof: type_name.setof,
    })
}

/// `CREATE TYPE name AS (...)`. A catalog-qualified name must name the current database, as `RangeVarGetCreationNamespace` requires.
pub(super) fn compile_create_composite_type(
    statement: &CompositeTypeStmt,
) -> Result<CreateCompositeType> {
    let relation = statement
        .typevar
        .as_ref()
        .ok_or_else(|| SQLError::Internal("composite type declaration has no name".into()))?;
    let name = range_var_name(relation)?;
    let attributes = statement
        .coldeflist
        .iter()
        .map(|node| {
            let Some(NodeEnum::ColumnDef(column)) = node.node.as_ref() else {
                return Err(SQLError::Internal(
                    "composite type declaration contains a malformed attribute".into(),
                ));
            };
            compile_attribute(column, super::types::preserve_type_reference)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(CreateCompositeType { name, attributes })
}
