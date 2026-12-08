//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_enum!(observe crate::ast::RoleSettingTarget {
    Role { role, database },
    Database(value0)
});
syntax_struct!(observe crate::ast::AlterRoleSettingStmt { target, action });

syntax_struct!(observe crate::ast::AlterRoleStmt {
    name,
    attributes,
    connection_limit,
    credentials,
    membership_action,
    members
});

syntax_enum!(observe crate::ast::AlterRoutineKind {
    Function,
    Procedure,
    Routine
});

syntax_struct!(observe crate::ast::AlterRoutineOwnerStmt {
    kind,
    name,
    arg_types,
    arg_type_references,
    new_owner
});

syntax_struct!(observe crate::ast::AlterRoutineStmt {
    kind,
    name,
    arg_types,
    arg_type_references,
    volatility,
    strict,
    security_definer,
    leakproof,
    parallel,
    support,
    cost,
    rows,
    config_actions,
    attribute_clauses
});

syntax_struct!(observe crate::ast::CreateRoleStmt {
    name,
    attributes,
    connection_limit,
    credentials,
    in_roles,
    role_members,
    admin_members
});

syntax_struct!(observe crate::ast::DropRoleStmt { names, if_exists });
syntax_struct!(observe crate::ast::DropOwnedStmt { roles, cascade });
syntax_struct!(observe crate::ast::ReassignOwnedStmt { roles, new_owner });
syntax_enum!(observe crate::ast::DefaultACLObject {
    Table,
    Sequence,
    Routine,
    Type,
    Schema,
    LargeObject
});
syntax_struct!(observe crate::ast::AlterDefaultPrivilegesStmt {
    owners,
    schemas,
    object,
    grantees,
    privileges,
    is_grant,
    grant_option
});

syntax_enum!(observe crate::ast::FunctionParallel {
    Unsafe,
    Restricted,
    Safe
});

syntax_struct!(observe crate::ast::GrantRoleStmt {
    granted_roles,
    grantee_roles,
    is_grant,
    options,
    grantor,
    cascade
});

syntax_struct!(observe crate::ast::GrantRoutineItem { name, arg_types });

syntax_struct!(observe crate::ast::GrantRoutineStmt {
    kind,
    is_grant,
    grant_option,
    grant_option_only,
    items,
    schemas,
    privileges,
    grantees,
    grantor,
    revoke_behavior
});

syntax_struct!(observe crate::ast::RenameRoleStmt { name, new_name });

syntax_struct!(observe crate::ast::RenameRoutineStmt {
    kind,
    name,
    arg_types,
    arg_type_references,
    new_name,
    set_schema
});

impl SyntaxCopy for crate::ast::RoleAttribute {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        copying.check()?;
        Ok(*self)
    }
}

syntax_enum!(observe crate::ast::RoleMembershipAction { Add, Drop });

syntax_struct!(observe crate::ast::RoleMembershipOptions {
    admin,
    inherit,
    set
});

syntax_enum!(observe crate::ast::RoutineConfigAction {
    Set { name, value },
    FromCurrent { name },
    Reset { name },
    ResetAll
});

syntax_enum!(observe crate::ast::RoutinePrivilege {
    Execute,
    Unsupported(value0),
    ColumnsUnsupported
});

syntax_enum!(observe crate::ast::RoutineRevokeBehavior { Restrict, Cascade });

syntax_struct!(observe crate::ast::RoutineSecurityAttributes {
    security_definer,
    leakproof
});

syntax_struct!(observe crate::ast::RoleCredentialOptions {
    password,
    valid_until
});
syntax_enum!(observe crate::ast::RolePassword { Null, Value(value) });
