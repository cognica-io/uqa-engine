//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lower parser-owned operator class and operator family objects to typed declarations.

use super::{
    domains::qualified_name,
    extract_string, operator_declarations,
    routines::{compile_object_with_args, compile_role_specification, compile_written_type},
    NodeEnum, Result, SQLError,
};
use crate::ast::{
    IndexClassDefinition, IndexMemberKind, IndexSupportAction as Action,
    IndexSupportCommand as Command, IndexSupportDrop, IndexSupportFunction,
    IndexSupportKind as Kind, IndexSupportMember as Member, IndexSupportOperator, IndexSupportSlot,
    IndexSupportTarget as Target, OperatorTarget, WrittenType,
};
use pg_query::protobuf::{
    AlterObjectSchemaStmt, AlterOpFamilyStmt, AlterOwnerStmt, CreateOpClassItem, CreateOpClassStmt,
    CreateOpFamilyStmt, DropBehavior, DropStmt, Node, ObjectType, RenameStmt,
};

// CreateOpClassItem.itemtype is an integer in the PostgreSQL parse tree.
// These are the OPCLASS_ITEM_* constants in nodes/parsenodes.h.
const OPERATOR: i32 = 1;
const FUNCTION: i32 = 2;
const STORAGE: i32 = 3;

fn invalid() -> SQLError {
    SQLError::Internal("invalid operator class or family parse tree".into())
}

pub(super) fn kind(kind: ObjectType) -> Option<Kind> {
    match kind {
        ObjectType::ObjectOpclass => Some(Kind::Class),
        ObjectType::ObjectOpfamily => Some(Kind::Family),
        _ => None,
    }
}

pub(super) fn target(kind: Kind, node: &Node) -> Result<Target> {
    let Some(NodeEnum::List(list)) = node.node.as_ref() else {
        return Err(invalid());
    };
    let (method, parts) = list.items.split_first().ok_or_else(invalid)?;
    Ok(Target {
        kind,
        method: extract_string(method)?,
        name: qualified_name(parts)?,
    })
}

fn item(node: &Node) -> Result<&CreateOpClassItem> {
    let Some(NodeEnum::CreateOpClassItem(item)) = node.node.as_ref() else {
        return Err(invalid());
    };
    Ok(item)
}

fn types(item: &CreateOpClassItem) -> Result<Vec<WrittenType>> {
    item.class_args
        .iter()
        .map(|n| operator_declarations::operand(n)?.ok_or_else(invalid))
        .collect()
}

fn member(node: &Node) -> Result<Member> {
    let item = item(node)?;
    let name = || item.name.as_ref().ok_or_else(invalid);
    match item.itemtype {
        OPERATOR => {
            let object = name()?;
            let signature = if object.objargs.is_empty() {
                OperatorTarget {
                    name: operator_declarations::name(super::tree::extract_strings(
                        &object.objname,
                    )?)?,
                    left: None,
                    right: None,
                }
            } else {
                operator_declarations::signature(object)?
            };
            Ok(Member::Operator(IndexSupportOperator {
                signature,
                strategy: item.number,
                order_family: optional_name(&item.order_family)?,
            }))
        }
        FUNCTION => Ok(Member::Function(IndexSupportFunction {
            signature: compile_object_with_args(name()?, "operator class support function")?,
            number: item.number,
            types: types(item)?,
        })),
        STORAGE => {
            compile_written_type(item.storedtype.as_ref().ok_or_else(invalid)?).map(Member::Storage)
        }
        _ => Err(invalid()),
    }
}

fn optional_name(nodes: &[Node]) -> Result<Option<String>> {
    (!nodes.is_empty())
        .then(|| qualified_name(nodes))
        .transpose()
}

fn slot(node: &Node) -> Result<IndexSupportSlot> {
    let item = item(node)?;
    let kind = match item.itemtype {
        OPERATOR => IndexMemberKind::Operator,
        FUNCTION => IndexMemberKind::Function,
        _ => return Err(invalid()),
    };
    Ok(IndexSupportSlot {
        kind,
        number: item.number,
        types: types(item)?,
    })
}

fn named(kind: Kind, method: &str, parts: &[Node]) -> Result<Target> {
    Ok(Target {
        kind,
        method: method.to_owned(),
        name: qualified_name(parts)?,
    })
}

pub(super) fn create_class(stmt: &CreateOpClassStmt) -> Result<Command> {
    Ok(Command {
        target: named(Kind::Class, &stmt.amname, &stmt.opclassname)?,
        action: Action::CreateClass(IndexClassDefinition {
            input: compile_written_type(stmt.datatype.as_ref().ok_or_else(invalid)?)?,
            family: optional_name(&stmt.opfamilyname)?,
            is_default: stmt.is_default,
            members: stmt.items.iter().map(member).collect::<Result<_>>()?,
        }),
    })
}

pub(super) fn create_family(stmt: &CreateOpFamilyStmt) -> Result<Command> {
    Ok(Command {
        target: named(Kind::Family, &stmt.amname, &stmt.opfamilyname)?,
        action: Action::CreateFamily,
    })
}

pub(super) fn change_family(stmt: &AlterOpFamilyStmt) -> Result<Command> {
    Ok(Command {
        target: named(Kind::Family, &stmt.amname, &stmt.opfamilyname)?,
        action: if stmt.is_drop {
            Action::Remove(stmt.items.iter().map(slot).collect::<Result<_>>()?)
        } else {
            Action::Add(stmt.items.iter().map(member).collect::<Result<_>>()?)
        },
    })
}

fn alter(kind: Kind, object: Option<&Node>, action: Action) -> Result<Command> {
    Ok(Command {
        target: target(kind, object.ok_or_else(invalid)?)?,
        action,
    })
}

pub(super) fn rename(kind: Kind, s: &RenameStmt) -> Result<Command> {
    alter(kind, s.object.as_deref(), Action::Rename(s.newname.clone()))
}

pub(super) fn owner(kind: Kind, s: &AlterOwnerStmt) -> Result<Command> {
    let role = compile_role_specification(s.newowner.as_ref().ok_or_else(invalid)?, "ALTER OWNER")?;
    alter(kind, s.object.as_deref(), Action::OwnerTo(role))
}

pub(super) fn move_schema(kind: Kind, s: &AlterObjectSchemaStmt) -> Result<Command> {
    alter(
        kind,
        s.object.as_deref(),
        Action::SetSchema(s.newschema.clone()),
    )
}

pub(super) fn drop(stmt: &DropStmt) -> Result<Command> {
    let [object] = stmt.objects.as_slice() else {
        return Err(invalid());
    };
    let kind = kind(stmt.remove_type()).ok_or_else(invalid)?;
    alter(
        kind,
        Some(object),
        Action::Drop(IndexSupportDrop {
            if_exists: stmt.missing_ok,
            cascade: stmt.behavior() == DropBehavior::DropCascade,
        }),
    )
}
