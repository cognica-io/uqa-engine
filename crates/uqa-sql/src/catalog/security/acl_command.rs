//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! An ACL command binds its recipients once and projects those identities after catalog waits.

use crate::catalog::roles::RoleDefinitions;
use crate::{
    ast::{RoleRecipient, RoleSpecification},
    catalog::roles::{
        identity::RoleBinding, resolve_acl_role_specification, resolve_role_specification,
        RoleReference, RoleReferenceNames,
    },
    SQLError,
};
use uqa_core::catalog_acl::ACLGrantee;

/// Resolve an explicit grantor before looking up command targets.
pub fn validate_requested_grantor(
    names: &dyn RoleReferenceNames,
    roles: &RoleDefinitions,
    requested: &RoleSpecification,
) -> Result<(), SQLError> {
    let name = resolve_role_specification(names, requested).catalog_name(roles)?;
    validate_grantor(Some(&name), &names.current_role(), roles)
}

/// `GRANTED BY` is checked before the command resolves its target objects or recipients.
pub fn validate_grantor(
    requested: Option<&str>,
    current: &(impl crate::catalog::roles::identity::RoleSubject + ?Sized),
    roles: &RoleDefinitions,
) -> Result<(), SQLError> {
    let Some(requested) = requested else {
        return Ok(());
    };
    if !roles.contains_key(requested) {
        return Err(SQLError::Routine {
            sqlstate: "42704".into(),
            message: format!("role \"{requested}\" does not exist"),
        });
    }
    if current.role_name(roles) != Some(requested) {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "grantor must be current user".into(),
        });
    }
    Ok(())
}

#[derive(Clone, Default)]
pub struct ACLCommandRoles {
    bound: Option<BoundACLRoles>,
}

#[derive(Clone)]
struct BoundACLRoles {
    grantees: Vec<Option<RoleBinding>>,
    grantor: Option<RoleBinding>,
    current_user: RoleReference,
}

pub struct ResolvedACLRoles {
    pub grantees: Vec<ACLGrantee>,
    pub requested_grantor: Option<String>,
    pub current_user: RoleReference,
}

impl ACLCommandRoles {
    /// Bind the role arguments while leaving the privilege and grant-option checks to each object's ACL.
    pub fn resolve(
        &mut self,
        names: &dyn RoleReferenceNames,
        roles: &RoleDefinitions,
        grantees: &[RoleRecipient],
        grantor: Option<&RoleSpecification>,
    ) -> Result<ResolvedACLRoles, SQLError> {
        self.resolve_validated(names, roles, grantees, grantor, |resolved| {
            validate_grantor(
                resolved.requested_grantor.as_deref(),
                &resolved.current_user,
                roles,
            )
        })
    }

    /// Preserve each object's validation order before retaining the complete command's role arguments.
    pub fn resolve_validated(
        &mut self,
        names: &dyn RoleReferenceNames,
        roles: &RoleDefinitions,
        grantees: &[RoleRecipient],
        grantor: Option<&RoleSpecification>,
        validate: impl FnOnce(&ResolvedACLRoles) -> Result<(), SQLError>,
    ) -> Result<ResolvedACLRoles, SQLError> {
        let resolved = if let Some(bound) = &self.bound {
            bound.resolve(roles)?
        } else {
            ResolvedACLRoles {
                grantees: grantees
                    .iter()
                    .map(|role| resolve_acl_role_specification(names, role, roles))
                    .collect::<Result<_, _>>()?,
                requested_grantor: grantor
                    .map(|role| resolve_role_specification(names, role).catalog_name(roles))
                    .transpose()?,
                current_user: names.current_role(),
            }
        };
        validate(&resolved)?;
        if self.bound.is_none() {
            self.bound = Some(BoundACLRoles {
                grantees: resolved
                    .grantees
                    .iter()
                    .map(|grantee| {
                        grantee
                            .role_name()
                            .map(|name| RoleReference::from(name).bind(roles))
                            .transpose()
                    })
                    .collect::<Result<_, _>>()?,
                grantor: resolved
                    .requested_grantor
                    .as_deref()
                    .map(|name| RoleReference::from(name).bind(roles))
                    .transpose()?,
                current_user: match &resolved.current_user {
                    RoleReference::Bound(_) => resolved.current_user.clone(),
                    RoleReference::Named(_) => RoleReference::Bound(std::sync::Arc::new(
                        resolved.current_user.bind(roles)?,
                    )),
                },
            });
        }
        Ok(resolved)
    }
}

impl BoundACLRoles {
    fn resolve(&self, roles: &RoleDefinitions) -> Result<ResolvedACLRoles, SQLError> {
        let name = |binding: &RoleBinding| {
            binding.revalidate(roles)?;
            binding.require_name(roles).map(str::to_owned)
        };
        Ok(ResolvedACLRoles {
            grantees: self
                .grantees
                .iter()
                .map(|binding| {
                    binding.as_ref().map_or_else(
                        || Ok(ACLGrantee::Public),
                        |binding| name(binding).map(ACLGrantee::Role),
                    )
                })
                .collect::<Result<_, _>>()?,
            requested_grantor: self.grantor.as_ref().map(name).transpose()?,
            current_user: self.current_user.clone(),
        })
    }
}

#[cfg(test)]
mod tests;
