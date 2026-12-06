//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    PolicyDefinitionChange, PolicyRoles, StoredPolicyPredicate, StoredRowPolicy, TableRowSecurity,
};
use crate::{ast::RowPolicyAction, SQLError, SQLNotice};

impl TableRowSecurity {
    /// Change a locked table's definitions after its predicates and recipients have been bound.
    pub fn change_policy(
        &mut self,
        table: &str,
        name: String,
        action: RowPolicyAction<StoredPolicyPredicate>,
        roles: Option<PolicyRoles>,
        allocate: impl FnOnce() -> Result<u32, SQLError>,
        notice: impl FnOnce(SQLNotice),
    ) -> Result<bool, SQLError> {
        let position = self.policies.iter().position(|policy| policy.name == name);
        let missing = || missing_policy(table, &name);
        match action {
            RowPolicyAction::Create {
                command,
                permissive,
                clauses,
            } => {
                if position.is_some() {
                    return Err(duplicate_policy(table, &name));
                }
                self.policies.push(StoredRowPolicy {
                    oid: allocate()?,
                    name,
                    command,
                    permissive,
                    roles: roles.unwrap_or(PolicyRoles::Public),
                    using: clauses.using,
                    with_check: clauses.with_check,
                });
            }
            RowPolicyAction::Alter(clauses) => {
                let policy = &mut self.policies[position.ok_or_else(missing)?];
                PolicyDefinitionChange::Alter.validate(policy.command, &clauses)?;
                if let Some(roles) = roles {
                    policy.roles = roles;
                }
                if clauses.using.is_some() {
                    policy.using = clauses.using;
                }
                if clauses.with_check.is_some() {
                    policy.with_check = clauses.with_check;
                }
            }
            RowPolicyAction::Rename(new) => {
                if self.policies.iter().any(|policy| policy.name == new) {
                    return Err(duplicate_policy(table, &new));
                }
                self.policies[position.ok_or_else(missing)?].name = new;
            }
            RowPolicyAction::Drop { if_exists, .. } => {
                let Some(position) = position else {
                    return missing_drop_policy(table, &name, if_exists, notice).map(|()| false);
                };
                self.policies.remove(position);
            }
        }
        Ok(true)
    }
}

pub fn missing_drop_policy(
    table: &str,
    name: &str,
    if_exists: bool,
    notice: impl FnOnce(SQLNotice),
) -> Result<(), SQLError> {
    if !if_exists {
        return Err(missing_policy(table, name));
    }
    notice(SQLNotice::notice(format!(
        "policy \"{name}\" for relation \"{table}\" does not exist, skipping"
    )));
    Ok(())
}

fn duplicate_policy(table: &str, name: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42710".into(),
        message: format!("policy \"{name}\" for table \"{table}\" already exists"),
    }
}

fn missing_policy(table: &str, name: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42704".into(),
        message: format!("policy \"{name}\" for table \"{table}\" does not exist"),
    }
}
