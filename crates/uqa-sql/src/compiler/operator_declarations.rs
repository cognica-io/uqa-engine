//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve operator names and written argument types until the DDL transaction selects a schema.

use super::{
    routines::compile_written_type,
    tree::{definition_option, extract_strings, option_name_parts, option_object_name},
    NodeEnum, Result, SQLError,
};
use crate::ast::{
    AlterOperator, AlterOperatorAction as Action, CreateOperator, DropOperator,
    OperatorAttribute as Attribute, OperatorName, OperatorTarget, WrittenType,
};
use pg_query::protobuf::{
    AlterObjectSchemaStmt, AlterOperatorStmt, AlterOwnerStmt, DefElem, DefineStmt, DropBehavior,
    DropStmt, Node, ObjectWithArgs,
};

pub(super) fn name(mut parts: Vec<String>) -> Result<OperatorName> {
    match parts.len() {
        1 | 2 => {
            let symbol = parts.pop().expect("operator has a name");
            Ok(OperatorName {
                schema: parts.pop(),
                symbol,
            })
        }
        _ => Err(SQLError::Routine {
            sqlstate: "42601".into(),
            message: "improper qualified operator name".into(),
        }),
    }
}

pub(super) fn operand(node: &Node) -> Result<Option<WrittenType>> {
    match node.node.as_ref() {
        None => Ok(None),
        Some(NodeEnum::TypeName(ty)) => compile_written_type(ty).map(Some),
        _ => Err(SQLError::Routine {
            sqlstate: "42601".into(),
            message: "operator argument must be a type name".into(),
        }),
    }
}

fn other_operator(option: &DefElem) -> Result<OperatorName> {
    name(option_name_parts(option)?.ok_or_else(|| invalid_option(option))?)
}

fn invalid_option(option: &DefElem) -> SQLError {
    SQLError::Routine {
        sqlstate: "42601".into(),
        message: format!("{} requires a parameter", option.defname),
    }
}

pub(super) fn create(statement: &DefineStmt) -> Result<CreateOperator> {
    let mut declaration = CreateOperator {
        target: OperatorTarget {
            name: name(extract_strings(&statement.defnames)?)?,
            left: None,
            right: None,
        },
        function: None,
        commutator: None,
        negator: None,
        restriction: None,
        join: None,
        hashes: false,
        merges: false,
        unrecognized: Vec::new(),
    };
    for node in &statement.definition {
        let option = attribute_node(node)?;
        let argument = || option.arg.as_deref().ok_or_else(|| invalid_option(option));
        let routine = || option_object_name(option)?.ok_or_else(|| invalid_option(option));
        // PostgreSQL's DefineOperator consumes the options in order. FUNCTION and
        // PROCEDURE select the same slot, and the final occurrence wins.
        match option.defname.as_str() {
            "leftarg" => declaration.target.left = operand(argument()?)?,
            "rightarg" => declaration.target.right = operand(argument()?)?,
            "function" | "procedure" => declaration.function = Some(routine()?),
            "sort1" | "sort2" | "ltcmp" | "gtcmp" => declaration.merges = true,
            _ => match attribute(option)? {
                Some(Attribute::Commutator(value)) => declaration.commutator = Some(value),
                Some(Attribute::Negator(value)) => declaration.negator = Some(value),
                Some(Attribute::Restriction(value)) => {
                    declaration.restriction = Some(value.ok_or_else(|| invalid_option(option))?);
                }
                Some(Attribute::Join(value)) => {
                    declaration.join = Some(value.ok_or_else(|| invalid_option(option))?);
                }
                Some(Attribute::Hashes(value)) => declaration.hashes = value,
                Some(Attribute::Merges(value)) => declaration.merges = value,
                None => declaration.unrecognized.push(option.defname.clone()),
            },
        }
    }
    Ok(declaration)
}

pub(super) fn target(node: &Node) -> Result<OperatorTarget> {
    let Some(NodeEnum::ObjectWithArgs(object)) = node.node.as_ref() else {
        return Err(SQLError::Internal("missing operator signature".into()));
    };
    signature(object)
}

pub(super) fn signature(object: &ObjectWithArgs) -> Result<OperatorTarget> {
    let [left, right] = object.objargs.as_slice() else {
        return Err(SQLError::Internal("malformed operator signature".into()));
    };
    Ok(OperatorTarget {
        name: name(extract_strings(&object.objname)?)?,
        left: operand(left)?,
        right: operand(right)?,
    })
}

pub(super) fn drop(statement: &DropStmt) -> Result<DropOperator> {
    Ok(DropOperator {
        operators: statement
            .objects
            .iter()
            .map(target)
            .collect::<Result<_>>()?,
        if_exists: statement.missing_ok,
        cascade: statement.behavior() == DropBehavior::DropCascade,
    })
}

fn attribute_node(node: &Node) -> Result<&DefElem> {
    let Some(NodeEnum::DefElem(option)) = node.node.as_ref() else {
        return Err(SQLError::Internal("malformed operator attribute".into()));
    };
    Ok(option)
}

fn attribute(option: &DefElem) -> Result<Option<Attribute>> {
    Ok(Some(match option.defname.as_str() {
        "commutator" => Attribute::Commutator(other_operator(option)?),
        "negator" => Attribute::Negator(other_operator(option)?),
        "restrict" => Attribute::Restriction(option_object_name(option)?),
        "join" => Attribute::Join(option_object_name(option)?),
        "hashes" => Attribute::Hashes(definition_option(option)?.boolean()?),
        "merges" => Attribute::Merges(definition_option(option)?.boolean()?),
        _ => return Ok(None),
    }))
}

fn missing_object() -> SQLError {
    SQLError::Internal("missing operator in ALTER OPERATOR".into())
}

pub(super) fn owner(stmt: &AlterOwnerStmt) -> Result<AlterOperator> {
    let spec = stmt.newowner.as_ref().ok_or_else(missing_object)?;
    Ok(AlterOperator {
        target: target(stmt.object.as_deref().ok_or_else(missing_object)?)?,
        action: Action::OwnerTo(super::routines::compile_role_specification(
            spec,
            "ALTER OPERATOR OWNER TO",
        )?),
    })
}

pub(super) fn move_schema(stmt: &AlterObjectSchemaStmt) -> Result<AlterOperator> {
    Ok(AlterOperator {
        target: target(stmt.object.as_deref().ok_or_else(missing_object)?)?,
        action: Action::SetSchema(stmt.newschema.clone()),
    })
}

pub(super) fn alter(stmt: &AlterOperatorStmt) -> Result<AlterOperator> {
    let target = signature(stmt.opername.as_ref().ok_or_else(missing_object)?)?;
    let attributes = stmt
        .options
        .iter()
        .map(|node| {
            let option = attribute_node(node)?;
            attribute(option)?.ok_or_else(|| {
                let reason = match option.defname.as_str() {
                    "function" | "procedure" | "leftarg" | "rightarg" => "cannot be changed",
                    _ => "not recognized",
                };
                SQLError::Routine {
                    sqlstate: "42601".into(),
                    message: format!(r#"operator attribute "{}" {reason}"#, option.defname),
                }
            })
        })
        .collect::<Result<_>>()?;
    Ok(AlterOperator {
        target,
        action: Action::Set(attributes),
    })
}
