//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    compile_function_type_name, compile_qualified_name, def_elem_bool, NodeEnum, Result, SQLError,
    Statement,
};
use crate::compiler::{extract_string, range_var_name};
mod credentials;
mod default_privileges;
pub(in crate::compiler) use default_privileges::compile_default_privileges;

pub(in crate::compiler) fn compile_acl_role_specification(
    role: &pg_query::protobuf::RoleSpec,
    context: &str,
) -> Result<crate::ast::RoleRecipient> {
    if role.roletype() == pg_query::protobuf::RoleSpecType::RolespecPublic {
        Ok(crate::ast::RoleRecipient::Public)
    } else {
        compile_role_specification(role, context).map(crate::ast::RoleRecipient::Role)
    }
}

pub(in crate::compiler) use crate::ast::RoutineTarget as CompiledRoutineTarget;

pub(in crate::compiler) fn compile_object_with_args(
    object: &pg_query::protobuf::ObjectWithArgs,
    context: &str,
) -> Result<CompiledRoutineTarget> {
    let name = compile_qualified_name(&object.objname, context)?;
    if object.args_unspecified {
        return Ok(CompiledRoutineTarget {
            name,
            arg_types: None,
            arg_type_references: Vec::new(),
        });
    }
    let mut types = Vec::with_capacity(object.objargs.len());
    let mut references = Vec::with_capacity(object.objargs.len());
    for argument in &object.objargs {
        let Some(NodeEnum::TypeName(type_name)) = argument.node.as_ref() else {
            return Err(SQLError::Unsupported(format!(
                "{context}: malformed argument type"
            )));
        };
        let compiled = compile_function_type_name(type_name)?;
        types.push(compiled.name);
        references.push(compiled.reference);
    }
    if references.iter().all(Option::is_none) {
        references.clear();
    }
    Ok(CompiledRoutineTarget {
        name,
        arg_types: Some(types),
        arg_type_references: references,
    })
}

pub(in crate::compiler) fn compile_alter_routine_owner(
    statement: &pg_query::protobuf::AlterOwnerStmt,
) -> Result<Statement> {
    use crate::ast::{AlterRoutineKind, AlterRoutineOwnerStmt};
    use pg_query::protobuf::ObjectType;
    if statement.object_type() == ObjectType::ObjectSchema {
        let target = statement
            .object
            .as_deref()
            .ok_or_else(|| SQLError::Internal("ALTER SCHEMA has no target".into()))?;
        let owner = statement
            .newowner
            .as_ref()
            .ok_or_else(|| SQLError::Internal("ALTER SCHEMA has no owner".into()))?;
        return Ok(Statement::AlterSchemaOwner {
            name: extract_string(target)?,
            new_owner: compile_role_specification(owner, "ALTER SCHEMA OWNER TO")?,
        });
    }
    let (kind, context) = match statement.object_type() {
        ObjectType::ObjectFunction => (AlterRoutineKind::Function, "ALTER FUNCTION"),
        ObjectType::ObjectProcedure => (AlterRoutineKind::Procedure, "ALTER PROCEDURE"),
        ObjectType::ObjectRoutine => (AlterRoutineKind::Routine, "ALTER ROUTINE"),
        other => {
            return Err(SQLError::Unsupported(format!(
                "ALTER OWNER target {other:?} is not supported"
            )))
        }
    };
    let Some(NodeEnum::ObjectWithArgs(object)) = statement
        .object
        .as_deref()
        .and_then(|object| object.node.as_ref())
    else {
        return Err(SQLError::Internal(format!(
            "{context}: malformed routine target"
        )));
    };
    let CompiledRoutineTarget {
        name,
        arg_types,
        arg_type_references,
    } = compile_object_with_args(object, context)?;
    let owner = statement
        .newowner
        .as_ref()
        .ok_or_else(|| SQLError::Internal(format!("{context}: owner is missing")))?;
    Ok(Statement::AlterRoutineOwner(AlterRoutineOwnerStmt {
        kind,
        name,
        arg_types,
        arg_type_references,
        new_owner: compile_role_specification(owner, context)?,
    }))
}

pub(in crate::compiler) fn compile_grant(
    statement: &pg_query::protobuf::GrantStmt,
) -> Result<Statement> {
    use pg_query::protobuf::ObjectType;
    match statement.objtype() {
        ObjectType::ObjectTable
        | ObjectType::ObjectLargeobject
        | ObjectType::ObjectParameterAcl => compile_grant_table(statement),
        ObjectType::ObjectSequence => compile_grant_sequence(statement),
        ObjectType::ObjectDatabase => compile_grant_database(statement),
        ObjectType::ObjectSchema => compile_grant_schema(statement),
        ObjectType::ObjectFdw | ObjectType::ObjectForeignServer => {
            let target = if statement.objtype() == ObjectType::ObjectFdw {
                crate::ast::ForeignUsageTarget::DataWrapper
            } else {
                crate::ast::ForeignUsageTarget::Server
            };
            compile_usage_grant(statement, target, |node| {
                let Some(NodeEnum::String(name)) = node.node.as_ref() else {
                    return Err(SQLError::Internal(
                        "malformed foreign privilege target".into(),
                    ));
                };
                Ok(name.sval.clone())
            })
            .map(Statement::GrantForeignUsage)
        }
        ObjectType::ObjectFunction | ObjectType::ObjectProcedure | ObjectType::ObjectRoutine => {
            compile_grant_routine(statement)
        }
        other => Err(SQLError::Unsupported(format!(
            "GRANT/REVOKE object type {other:?} is not supported"
        ))),
    }
}

pub(in crate::compiler) fn compile_usage_grant<K>(
    stmt: &pg_query::protobuf::GrantStmt,
    kind: K,
    object_name: impl FnMut(&pg_query::protobuf::Node) -> Result<String>,
) -> Result<crate::ast::GrantTypeStmt<K>> {
    use crate::ast::{GrantTypeStmt, TypePrivilege, TypeRevokeBehavior};
    use pg_query::protobuf::{DropBehavior, GrantTargetType};
    if stmt.targtype() != GrantTargetType::AclTargetObject {
        return Err(SQLError::Internal(
            "USAGE requires explicit object targets".into(),
        ));
    }
    let mut privileges = Vec::with_capacity(stmt.privileges.len().max(1));
    for privilege in &stmt.privileges {
        let Some(NodeEnum::AccessPriv(privilege)) = privilege.node.as_ref() else {
            return Err(SQLError::Internal(
                "GRANT/REVOKE contains a malformed privilege".into(),
            ));
        };
        let privilege =
            if privilege.priv_name.eq_ignore_ascii_case("usage") && privilege.cols.is_empty() {
                TypePrivilege::Usage
            } else {
                TypePrivilege::Unsupported(privilege.priv_name.to_ascii_uppercase())
            };
        if !privileges.contains(&privilege) {
            privileges.push(privilege);
        }
    }
    if privileges.is_empty() {
        privileges.push(TypePrivilege::Usage);
    }
    let names = stmt
        .objects
        .iter()
        .map(object_name)
        .collect::<Result<Vec<_>>>()?;
    let grantees = compile_acl_grantees(stmt)?;
    let grantor = stmt
        .grantor
        .as_ref()
        .map(|role| compile_role_specification(role, "GRANTED BY"))
        .transpose()?;
    Ok(GrantTypeStmt {
        kind,
        is_grant: stmt.is_grant,
        grant_option: stmt.grant_option,
        grant_option_only: !stmt.is_grant && stmt.grant_option,
        privileges,
        names,
        grantees,
        grantor,
        revoke_behavior: if matches!(stmt.behavior(), DropBehavior::DropCascade) {
            TypeRevokeBehavior::Cascade
        } else {
            TypeRevokeBehavior::Restrict
        },
    })
}

fn compile_acl_grantees(
    statement: &pg_query::protobuf::GrantStmt,
) -> Result<Vec<crate::ast::RoleRecipient>> {
    compile_role_recipients(&statement.grantees, "GRANT/REVOKE")
}

pub(in crate::compiler) fn compile_role_recipients(
    nodes: &[pg_query::protobuf::Node],
    context: &str,
) -> Result<Vec<crate::ast::RoleRecipient>> {
    nodes
        .iter()
        .map(|grantee| {
            let Some(NodeEnum::RoleSpec(role)) = grantee.node.as_ref() else {
                return Err(SQLError::Internal(format!(
                    "{context} contains a malformed grantee"
                )));
            };
            compile_acl_role_specification(role, context)
        })
        .collect()
}

fn compile_grant_table(statement: &pg_query::protobuf::GrantStmt) -> Result<Statement> {
    use crate::ast::{GrantTableStmt, TableRevokeBehavior};
    use pg_query::protobuf::DropBehavior;

    let target = compile_grant_table_target(statement)?;
    let privileges = compile_grant_table_privileges(statement)?;
    let grantees = compile_acl_grantees(statement)?;
    let grantor = statement
        .grantor
        .as_ref()
        .map(|role| compile_role_specification(role, "GRANTED BY"))
        .transpose()?;
    Ok(Statement::GrantTable(GrantTableStmt {
        is_grant: statement.is_grant,
        grant_option: statement.grant_option,
        grant_option_only: !statement.is_grant && statement.grant_option,
        privileges,
        target,
        grantees,
        grantor,
        revoke_behavior: if matches!(statement.behavior(), DropBehavior::DropCascade) {
            TableRevokeBehavior::Cascade
        } else {
            TableRevokeBehavior::Restrict
        },
    }))
}

fn compile_grant_table_target(
    statement: &pg_query::protobuf::GrantStmt,
) -> Result<crate::ast::GrantTableTarget> {
    use crate::ast::GrantTableTarget;
    use pg_query::protobuf::GrantTargetType;

    match statement.targtype() {
        GrantTargetType::AclTargetObject
            if statement.objtype() == pg_query::protobuf::ObjectType::ObjectLargeobject =>
        {
            let oid_literals = statement
                .objects
                .iter()
                .map(|node| crate::compiler::tree::large_object_literal(node, "GRANT/REVOKE"))
                .collect::<Result<_>>()?;
            Ok(GrantTableTarget::LargeObjects { oid_literals })
        }
        GrantTargetType::AclTargetObject
            if statement.objtype() == pg_query::protobuf::ObjectType::ObjectParameterAcl =>
        {
            Ok(GrantTableTarget::Parameters {
                names: crate::compiler::tree::extract_strings(&statement.objects)?,
            })
        }
        GrantTargetType::AclTargetObject => {
            let mut names = Vec::with_capacity(statement.objects.len());
            for object in &statement.objects {
                let Some(NodeEnum::RangeVar(relation)) = object.node.as_ref() else {
                    return Err(SQLError::Internal(
                        "GRANT/REVOKE contains a malformed table target".into(),
                    ));
                };
                names.push(range_var_name(relation)?);
            }
            Ok(GrantTableTarget::Relations { names })
        }
        GrantTargetType::AclTargetAllInSchema => {
            let schemas = statement
                .objects
                .iter()
                .map(|object| {
                    let Some(NodeEnum::String(schema)) = object.node.as_ref() else {
                        return Err(SQLError::Internal(
                            "GRANT/REVOKE contains a malformed schema target".into(),
                        ));
                    };
                    Ok(schema.sval.clone())
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(GrantTableTarget::AllTablesInSchemas { schemas })
        }
        other => Err(SQLError::Unsupported(format!(
            "table privileges do not support target type {other:?}"
        ))),
    }
}

fn compile_grant_table_privileges(
    statement: &pg_query::protobuf::GrantStmt,
) -> Result<Vec<crate::ast::TablePrivilegeSpec>> {
    use crate::ast::{TablePrivilege, TablePrivilegeSpec};

    let mut privileges = Vec::with_capacity(statement.privileges.len());
    for privilege in &statement.privileges {
        let Some(NodeEnum::AccessPriv(privilege)) = privilege.node.as_ref() else {
            return Err(SQLError::Internal(
                "GRANT/REVOKE contains a malformed privilege".into(),
            ));
        };
        let privilege_name = match privilege.priv_name.as_str() {
            "select" => TablePrivilege::Select,
            "insert" => TablePrivilege::Insert,
            "update" => TablePrivilege::Update,
            "delete" => TablePrivilege::Delete,
            "truncate" => TablePrivilege::Truncate,
            "references" => TablePrivilege::References,
            "trigger" => TablePrivilege::Trigger,
            "maintain" => TablePrivilege::Maintain,
            "usage" => TablePrivilege::Usage,
            "temp" | "temporary" => TablePrivilege::Unsupported("TEMP".into()),
            name @ ("execute" | "create" | "connect" | "set" | "alter system") => {
                TablePrivilege::Unsupported(name.to_ascii_uppercase())
            }
            name => TablePrivilege::Unrecognized(name.to_owned()),
        };
        let columns = privilege
            .cols
            .iter()
            .map(|column| {
                let Some(NodeEnum::String(column)) = column.node.as_ref() else {
                    return Err(SQLError::Internal(
                        "GRANT/REVOKE contains a malformed column privilege".into(),
                    ));
                };
                Ok(column.sval.clone())
            })
            .collect::<Result<Vec<_>>>()?;
        let names = if privilege.priv_name.is_empty() && !columns.is_empty() {
            vec![
                TablePrivilege::Select,
                TablePrivilege::Insert,
                TablePrivilege::Update,
                TablePrivilege::References,
            ]
        } else {
            vec![privilege_name]
        };
        for name in names {
            let spec = TablePrivilegeSpec {
                privilege: name,
                columns: columns.clone(),
            };
            if !privileges.contains(&spec) {
                privileges.push(spec);
            }
        }
    }
    Ok(privileges)
}

fn compile_grant_database(statement: &pg_query::protobuf::GrantStmt) -> Result<Statement> {
    use crate::ast::{DatabasePrivilege, DatabaseRevokeBehavior, GrantDatabaseStmt};
    use pg_query::protobuf::{DropBehavior, GrantTargetType};

    if statement.targtype() != GrantTargetType::AclTargetObject {
        return Err(SQLError::Unsupported(
            "database privileges require explicit database targets".into(),
        ));
    }
    let privileges = if statement.privileges.is_empty() {
        vec![
            DatabasePrivilege::Connect,
            DatabasePrivilege::Create,
            DatabasePrivilege::Temporary,
        ]
    } else {
        let mut privileges = Vec::with_capacity(statement.privileges.len());
        for privilege in &statement.privileges {
            let Some(NodeEnum::AccessPriv(privilege)) = privilege.node.as_ref() else {
                return Err(SQLError::Internal(
                    "GRANT/REVOKE contains a malformed privilege".into(),
                ));
            };
            let privilege = match privilege.priv_name.to_ascii_lowercase().as_str() {
                "connect" if privilege.cols.is_empty() => DatabasePrivilege::Connect,
                "create" if privilege.cols.is_empty() => DatabasePrivilege::Create,
                "temporary" | "temp" if privilege.cols.is_empty() => DatabasePrivilege::Temporary,
                _ => DatabasePrivilege::Unsupported(privilege.priv_name.to_ascii_uppercase()),
            };
            if !privileges.contains(&privilege) {
                privileges.push(privilege);
            }
        }
        privileges
    };
    let databases = statement
        .objects
        .iter()
        .map(|object| {
            let Some(NodeEnum::String(database)) = object.node.as_ref() else {
                return Err(SQLError::Internal(
                    "GRANT/REVOKE contains a malformed database target".into(),
                ));
            };
            Ok(database.sval.clone())
        })
        .collect::<Result<Vec<_>>>()?;
    let grantees = compile_acl_grantees(statement)?;
    let grantor = statement
        .grantor
        .as_ref()
        .map(|role| compile_role_specification(role, "GRANTED BY"))
        .transpose()?;
    Ok(Statement::GrantDatabase(GrantDatabaseStmt {
        is_grant: statement.is_grant,
        grant_option: statement.grant_option,
        grant_option_only: !statement.is_grant && statement.grant_option,
        privileges,
        databases,
        grantees,
        grantor,
        revoke_behavior: if matches!(statement.behavior(), DropBehavior::DropCascade) {
            DatabaseRevokeBehavior::Cascade
        } else {
            DatabaseRevokeBehavior::Restrict
        },
    }))
}

fn compile_grant_schema(statement: &pg_query::protobuf::GrantStmt) -> Result<Statement> {
    use crate::ast::{GrantSchemaStmt, SchemaPrivilege, SchemaRevokeBehavior};
    use pg_query::protobuf::{DropBehavior, GrantTargetType};

    if statement.targtype() != GrantTargetType::AclTargetObject {
        return Err(SQLError::Unsupported(
            "schema privileges require explicit schema targets".into(),
        ));
    }
    let privileges = if statement.privileges.is_empty() {
        vec![SchemaPrivilege::Usage, SchemaPrivilege::Create]
    } else {
        let mut privileges = Vec::with_capacity(statement.privileges.len());
        for privilege in &statement.privileges {
            let Some(NodeEnum::AccessPriv(privilege)) = privilege.node.as_ref() else {
                return Err(SQLError::Internal(
                    "GRANT/REVOKE contains a malformed privilege".into(),
                ));
            };
            let privilege = match privilege.priv_name.to_ascii_lowercase().as_str() {
                "usage" if privilege.cols.is_empty() => SchemaPrivilege::Usage,
                "create" if privilege.cols.is_empty() => SchemaPrivilege::Create,
                _ => SchemaPrivilege::Unsupported(privilege.priv_name.to_ascii_uppercase()),
            };
            if !privileges.contains(&privilege) {
                privileges.push(privilege);
            }
        }
        privileges
    };
    let schemas = statement
        .objects
        .iter()
        .map(|object| {
            let Some(NodeEnum::String(schema)) = object.node.as_ref() else {
                return Err(SQLError::Internal(
                    "GRANT/REVOKE contains a malformed schema target".into(),
                ));
            };
            Ok(schema.sval.clone())
        })
        .collect::<Result<Vec<_>>>()?;
    let grantees = compile_acl_grantees(statement)?;
    let grantor = statement
        .grantor
        .as_ref()
        .map(|role| compile_role_specification(role, "GRANTED BY"))
        .transpose()?;
    Ok(Statement::GrantSchema(GrantSchemaStmt {
        is_grant: statement.is_grant,
        grant_option: statement.grant_option,
        grant_option_only: !statement.is_grant && statement.grant_option,
        privileges,
        schemas,
        grantees,
        grantor,
        revoke_behavior: if matches!(statement.behavior(), DropBehavior::DropCascade) {
            SchemaRevokeBehavior::Cascade
        } else {
            SchemaRevokeBehavior::Restrict
        },
    }))
}

mod routine_grants;
use routine_grants::compile_grant_routine;

fn compile_grant_sequence(statement: &pg_query::protobuf::GrantStmt) -> Result<Statement> {
    use crate::ast::{GrantSequenceStmt, SequencePrivilege, SequenceRevokeBehavior};
    use pg_query::protobuf::DropBehavior;

    let target = compile_grant_sequence_target(statement)?;
    let privileges = if statement.privileges.is_empty() {
        vec![
            SequencePrivilege::Select,
            SequencePrivilege::Update,
            SequencePrivilege::Usage,
        ]
    } else {
        let mut privileges = Vec::with_capacity(statement.privileges.len());
        for privilege in &statement.privileges {
            let Some(NodeEnum::AccessPriv(privilege)) = privilege.node.as_ref() else {
                return Err(SQLError::Internal(
                    "GRANT/REVOKE contains a malformed privilege".into(),
                ));
            };
            let privilege = if privilege.cols.is_empty() {
                match privilege.priv_name.to_ascii_lowercase().as_str() {
                    "select" => SequencePrivilege::Select,
                    "update" => SequencePrivilege::Update,
                    "usage" => SequencePrivilege::Usage,
                    _ => SequencePrivilege::Unsupported(privilege.priv_name.to_ascii_uppercase()),
                }
            } else {
                SequencePrivilege::ColumnsUnsupported
            };
            if !privileges.contains(&privilege) {
                privileges.push(privilege);
            }
        }
        privileges
    };
    let grantees = compile_acl_grantees(statement)?;
    let grantor = statement
        .grantor
        .as_ref()
        .map(|role| compile_role_specification(role, "GRANTED BY"))
        .transpose()?;
    Ok(Statement::GrantSequence(GrantSequenceStmt {
        is_grant: statement.is_grant,
        grant_option: statement.grant_option,
        grant_option_only: !statement.is_grant && statement.grant_option,
        privileges,
        target,
        grantees,
        grantor,
        revoke_behavior: if matches!(statement.behavior(), DropBehavior::DropCascade) {
            SequenceRevokeBehavior::Cascade
        } else {
            SequenceRevokeBehavior::Restrict
        },
    }))
}

fn compile_grant_sequence_target(
    statement: &pg_query::protobuf::GrantStmt,
) -> Result<crate::ast::GrantSequenceTarget> {
    use crate::ast::GrantSequenceTarget;
    use pg_query::protobuf::{GrantTargetType, ObjectType};

    let object_type = statement.objtype();
    match statement.targtype() {
        GrantTargetType::AclTargetObject => {
            let mut names = Vec::with_capacity(statement.objects.len());
            for object in &statement.objects {
                let Some(NodeEnum::RangeVar(relation)) = object.node.as_ref() else {
                    return Err(SQLError::Internal(
                        "GRANT/REVOKE contains a malformed sequence target".into(),
                    ));
                };
                names.push(range_var_name(relation)?);
            }
            Ok(GrantSequenceTarget::Sequences { names })
        }
        GrantTargetType::AclTargetAllInSchema if object_type == ObjectType::ObjectSequence => {
            let schemas = statement
                .objects
                .iter()
                .map(|object| {
                    let Some(NodeEnum::String(schema)) = object.node.as_ref() else {
                        return Err(SQLError::Internal(
                            "GRANT/REVOKE contains a malformed schema target".into(),
                        ));
                    };
                    Ok(schema.sval.clone())
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(GrantSequenceTarget::AllSequencesInSchemas { schemas })
        }
        other => Err(SQLError::Unsupported(format!(
            "sequence privileges do not support target type {other:?}"
        ))),
    }
}

pub(in crate::compiler) fn compile_role_specification(
    role: &pg_query::protobuf::RoleSpec,
    context: &str,
) -> Result<crate::ast::RoleSpecification> {
    use crate::ast::RoleSpecification;
    use pg_query::protobuf::RoleSpecType;
    match role.roletype() {
        RoleSpecType::RolespecCstring => Ok(RoleSpecification::Named(role.rolename.clone())),
        RoleSpecType::RolespecCurrentRole | RoleSpecType::RolespecCurrentUser => {
            Ok(RoleSpecification::CurrentUser)
        }
        RoleSpecType::RolespecSessionUser => Ok(RoleSpecification::SessionUser),
        RoleSpecType::RolespecPublic => Ok(RoleSpecification::Named("public".into())),
        other => Err(SQLError::Unsupported(format!(
            "{context}: role specification {other:?} is not supported"
        ))),
    }
}

fn compile_role_list(
    nodes: &[pg_query::protobuf::Node],
    context: &str,
) -> Result<Vec<crate::ast::RoleSpecification>> {
    nodes
        .iter()
        .map(|node| {
            let Some(NodeEnum::RoleSpec(role)) = node.node.as_ref() else {
                return Err(SQLError::Internal(format!(
                    "{context} contains a malformed role specification"
                )));
            };
            compile_role_specification(role, context)
        })
        .collect()
}

pub(in crate::compiler) fn compile_grant_role(
    statement: &pg_query::protobuf::GrantRoleStmt,
) -> Result<Statement> {
    use crate::ast::{GrantRoleStmt, RoleMembershipOptions};
    use pg_query::protobuf::DropBehavior;

    let granted_roles = statement
        .granted_roles
        .iter()
        .map(|node| {
            let Some(NodeEnum::AccessPriv(role)) = node.node.as_ref() else {
                return Err(SQLError::Internal(
                    "GRANT/REVOKE ROLE contains a malformed granted role".into(),
                ));
            };
            if !role.cols.is_empty() {
                return Err(SQLError::Routine {
                    sqlstate: "42601".into(),
                    message: "column lists are not valid for role membership".into(),
                });
            }
            Ok(role.priv_name.clone())
        })
        .collect::<Result<Vec<_>>>()?;
    let members = compile_role_list(&statement.grantee_roles, "GRANT/REVOKE ROLE")?;
    let mut options = RoleMembershipOptions::default();
    for option in &statement.opt {
        let Some(NodeEnum::DefElem(option)) = option.node.as_ref() else {
            return Err(SQLError::Internal(
                "GRANT/REVOKE ROLE contains a malformed option".into(),
            ));
        };
        let slot = match option.defname.to_ascii_lowercase().as_str() {
            "admin" => &mut options.admin,
            "inherit" => &mut options.inherit,
            "set" => &mut options.set,
            other => {
                return Err(SQLError::Unsupported(format!(
                    "GRANT/REVOKE ROLE option `{other}` is not supported"
                )))
            }
        };
        if slot.is_some() {
            return Err(SQLError::Routine {
                sqlstate: "42601".into(),
                message: format!(
                    "conflicting or redundant role membership option `{}`",
                    option.defname
                ),
            });
        }
        *slot = Some(def_elem_bool(option, "GRANT/REVOKE ROLE option")?);
    }
    let grantor = statement
        .grantor
        .as_ref()
        .map(|role| compile_role_specification(role, "GRANTED BY"))
        .transpose()?;
    Ok(Statement::GrantRole(GrantRoleStmt {
        granted_roles,
        grantee_roles: members,
        is_grant: statement.is_grant,
        options,
        grantor,
        cascade: matches!(statement.behavior(), DropBehavior::DropCascade),
    }))
}

fn boolean_role_attribute(
    name: &str,
    element: &pg_query::protobuf::DefElem,
) -> Result<Option<(crate::ast::RoleAttribute, bool)>> {
    use crate::ast::RoleAttribute;
    let (attribute, keyword) = match name {
        "superuser" => (RoleAttribute::Superuser, "SUPERUSER"),
        "inherit" => (RoleAttribute::Inherit, "INHERIT"),
        "createrole" => (RoleAttribute::CreateRole, "CREATEROLE"),
        "createdb" => (RoleAttribute::CreateDatabase, "CREATEDB"),
        "canlogin" => (RoleAttribute::Login, "LOGIN"),
        "isreplication" => (RoleAttribute::Replication, "REPLICATION"),
        "bypassrls" => (RoleAttribute::BypassRLS, "BYPASSRLS"),
        _ => return Ok(None),
    };
    Ok(Some((attribute, def_elem_bool(element, keyword)?)))
}

fn role_option_i32(element: &pg_query::protobuf::DefElem, context: &str) -> Result<i32> {
    match element
        .arg
        .as_ref()
        .and_then(|argument| argument.node.as_ref())
    {
        Some(NodeEnum::Integer(value)) => Ok(value.ival),
        other => Err(SQLError::TypeMismatch(format!(
            "{context} expects an integer, got {other:?}"
        ))),
    }
}

pub(in crate::compiler) fn compile_create_role(
    statement: &pg_query::protobuf::CreateRoleStmt,
) -> Result<Statement> {
    use crate::ast::{CreateRoleStmt, RoleAttribute};
    use pg_query::protobuf::RoleStmtType;
    let mut attributes = uqa_core::memory::OwnedSet::from([RoleAttribute::Inherit]);
    if statement.stmt_type() == RoleStmtType::RolestmtUser {
        attributes.insert(RoleAttribute::Login);
    }
    let mut role = CreateRoleStmt {
        name: statement.role.clone(),
        attributes,
        connection_limit: -1,
        credentials: crate::ast::RoleCredentialOptions::default(),
        in_roles: Vec::new(),
        role_members: Vec::new(),
        admin_members: Vec::new(),
    };
    for option in &statement.options {
        let Some(NodeEnum::DefElem(element)) = option.node.as_ref() else {
            return Err(SQLError::Internal(
                "CREATE ROLE has a malformed option".into(),
            ));
        };
        if credentials::assign(&mut role.credentials, element)? {
            continue;
        }
        let option_name = element.defname.to_ascii_lowercase();
        if let Some((attribute, enabled)) = boolean_role_attribute(&option_name, element)? {
            if enabled {
                role.attributes.insert(attribute);
            } else {
                role.attributes.remove(&attribute);
            }
            continue;
        }
        match option_name.as_str() {
            "connectionlimit" => {
                role.connection_limit = role_option_i32(element, "CONNECTION LIMIT")?;
            }
            name => {
                let memberships = match name {
                    "addroleto" => &mut role.in_roles,
                    "rolemembers" => &mut role.role_members,
                    "adminmembers" => &mut role.admin_members,
                    other => {
                        return Err(SQLError::Unsupported(format!(
                            "CREATE ROLE option `{other}` is not supported"
                        )))
                    }
                };
                let Some(NodeEnum::List(roles)) =
                    element.arg.as_ref().and_then(|node| node.node.as_ref())
                else {
                    return Err(SQLError::Internal(format!(
                        "CREATE ROLE option `{}` has a malformed role list",
                        element.defname
                    )));
                };
                memberships.extend(compile_role_list(&roles.items, "CREATE ROLE membership")?);
            }
        }
    }
    Ok(Statement::CreateRole(role))
}

pub(in crate::compiler) fn compile_alter_role(
    statement: &pg_query::protobuf::AlterRoleStmt,
) -> Result<Statement> {
    use crate::ast::AlterRoleStmt;
    let role = statement
        .role
        .as_ref()
        .ok_or_else(|| SQLError::Internal("ALTER ROLE has no target".into()))?;
    let mut alter = AlterRoleStmt {
        name: compile_role_specification(role, "ALTER ROLE")?,
        attributes: uqa_core::memory::OwnedMap::new(),
        connection_limit: None,
        credentials: crate::ast::RoleCredentialOptions::default(),
        membership_action: None,
        members: Vec::new(),
    };
    let membership_option = statement.options.iter().find_map(|option| {
        let NodeEnum::DefElem(element) = option.node.as_ref()? else {
            return None;
        };
        (element.defname == "rolemembers").then_some(element)
    });
    if let Some(element) = membership_option {
        use crate::ast::RoleMembershipAction;
        let Some(NodeEnum::List(roles)) = element.arg.as_ref().and_then(|node| node.node.as_ref())
        else {
            return Err(SQLError::Internal(
                "ALTER GROUP has a malformed member list".into(),
            ));
        };
        alter.membership_action = Some(if statement.action > 0 {
            RoleMembershipAction::Add
        } else {
            RoleMembershipAction::Drop
        });
        alter.members = compile_role_list(&roles.items, "ALTER GROUP")?;
        return Ok(Statement::AlterRole(alter));
    }
    for option in &statement.options {
        let Some(NodeEnum::DefElem(element)) = option.node.as_ref() else {
            return Err(SQLError::Internal(
                "ALTER ROLE has a malformed option".into(),
            ));
        };
        if credentials::assign(&mut alter.credentials, element)? {
            continue;
        }
        let option_name = element.defname.to_ascii_lowercase();
        if let Some((attribute, enabled)) = boolean_role_attribute(&option_name, element)? {
            alter.attributes.insert(attribute, enabled);
            continue;
        }
        match option_name.as_str() {
            "connectionlimit" => {
                alter.connection_limit = Some(role_option_i32(element, "CONNECTION LIMIT")?);
            }
            other => {
                return Err(SQLError::Unsupported(format!(
                    "ALTER ROLE option `{other}` is not supported"
                )))
            }
        }
    }
    Ok(Statement::AlterRole(alter))
}

pub(in crate::compiler) fn compile_drop_owned(
    statement: &pg_query::protobuf::DropOwnedStmt,
) -> Result<Statement> {
    Ok(Statement::DropOwned(crate::ast::DropOwnedStmt {
        roles: compile_role_list(&statement.roles, "DROP OWNED")?,
        cascade: statement.behavior() == pg_query::protobuf::DropBehavior::DropCascade,
    }))
}

pub(in crate::compiler) fn compile_reassign_owned(
    statement: &pg_query::protobuf::ReassignOwnedStmt,
) -> Result<Statement> {
    let new_owner = statement
        .newrole
        .as_ref()
        .ok_or_else(|| SQLError::Internal("REASSIGN OWNED has no new owner".into()))?;
    Ok(Statement::ReassignOwned(crate::ast::ReassignOwnedStmt {
        roles: compile_role_list(&statement.roles, "REASSIGN OWNED")?,
        new_owner: compile_role_specification(new_owner, "REASSIGN OWNED")?,
    }))
}

pub(in crate::compiler) fn compile_drop_role(
    statement: &pg_query::protobuf::DropRoleStmt,
) -> Result<Statement> {
    use crate::ast::DropRoleStmt;
    let names = compile_role_list(&statement.roles, "DROP ROLE")?;
    Ok(Statement::DropRole(DropRoleStmt {
        names,
        if_exists: statement.missing_ok,
    }))
}
