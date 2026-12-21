//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    PolicyDefinitionChange, PolicyRoles, StoredPolicyPredicate, StoredRowPolicy, TableRowSecurity,
};
use crate::{
    ast::RowPolicyAction,
    catalog::resolution::{AttachedObject::Policy, AttachmentTarget},
    SQLError, SQLNotice,
};

impl TableRowSecurity {
    /// Change a locked table's definitions after its predicates and recipients have been bound.
    pub fn change_policy(
        &mut self,
        target: AttachmentTarget<'_>,
        name: String,
        action: RowPolicyAction<StoredPolicyPredicate>,
        roles: Option<PolicyRoles>,
        allocate: impl FnOnce() -> Result<u32, SQLError>,
        notice: impl FnOnce(SQLNotice),
    ) -> Result<bool, SQLError> {
        let position = self.policies.iter().position(|policy| policy.name == name);
        let missing = || Policy.undefined(&name, target.relation);
        match action {
            RowPolicyAction::Create {
                command,
                permissive,
                clauses,
            } => {
                if position.is_some() {
                    return Err(Policy.duplicate(&name, target.relation));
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
                    return Err(Policy.duplicate(&new, target.relation));
                }
                self.policies[position.ok_or_else(missing)?].name = new;
            }
            RowPolicyAction::Drop { if_exists, .. } => {
                let Some(position) = position else {
                    return Policy
                        .missing_drop(target, &name, if_exists, notice)
                        .map(|()| false);
                };
                self.policies.remove(position);
            }
        }
        Ok(true)
    }
}
