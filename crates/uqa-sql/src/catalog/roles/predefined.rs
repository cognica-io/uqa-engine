//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bootstrap declarations and the memberships installed by `PostgreSQL`'s `system_functions.sql`.

use super::{
    identity::{RoleBinding, RoleSubject},
    RoleDefinition, RoleDefinitions, RoleMembership, RoleMemberships,
};
use crate::{plan::copy::SyntaxProduction, SQLError};
use std::sync::LazyLock;
use uqa_core::{
    catalog_role::PredefinedRole,
    memory::{MemoryBudget, Produced, ProductionControl},
};

impl RoleSubject for PredefinedRole {
    fn role_name<'a>(&'a self, roles: &'a RoleDefinitions) -> Option<&'a str> {
        self.role_definition(roles).map(|role| role.name.as_str())
    }

    fn role_definition<'a>(&self, roles: &'a RoleDefinitions) -> Option<&'a RoleDefinition> {
        roles
            .get(self.name)
            .filter(|role| role.identity() == self.identity)
            .or_else(|| {
                (self.identity == super::RoleIdentity::BOOTSTRAP)
                    .then(|| self.identity.role_definition(roles))
                    .flatten()
            })
    }
}

pub(super) fn definition(
    declaration: PredefinedRole,
    control: &ProductionControl<'_>,
) -> Result<Produced<RoleDefinition>, SQLError> {
    let output = SyntaxProduction::new(*control);
    let value = RoleDefinition {
        oid: declaration.identity.oid,
        object_id: declaration.identity.object_id,
        revision: 1,
        name: output.text(declaration.name)?,
        attributes: output.set_copy(declaration.attributes.iter().copied())?,
        connection_limit: declaration.connection_limit,
        password: None,
        valid_until: None,
    };
    output.finish(value)
}

impl RoleDefinitions {
    pub fn initial_catalog() -> Self {
        static INITIAL: LazyLock<RoleDefinitions> = LazyLock::new(|| {
            let mut roles = RoleDefinitions::new();
            for &declaration in PredefinedRole::ALL {
                let role = definition(declaration, &ProductionControl::uncontrolled())
                    .expect("bootstrap role declaration")
                    .into_uncontrolled()
                    .expect("uncontrolled bootstrap declaration");
                roles
                    .insert(role.name.clone(), role)
                    .expect("bootstrap role catalog");
            }
            roles
        });
        INITIAL
            .clone()
            .into_mutation_budget(&MemoryBudget::new(usize::MAX))
    }

    /// Install new system identities once when upgrading a role catalog. Never give an existing user role the authority of a system identity.
    pub fn install_predefined(&mut self) -> Result<(), SQLError> {
        for (name, role) in &Self::initial_catalog() {
            if role.identity() == super::RoleIdentity::BOOTSTRAP {
                continue;
            }
            match self.get(name) {
                Some(previous) if previous.identity() == role.identity() => (),
                Some(_) => {
                    return Err(SQLError::Internal(format!(
                        "existing role \"{name}\" conflicts with a PostgreSQL predefined role"
                    )))
                }
                None => {
                    self.insert(name.clone(), role.clone())?;
                }
            }
        }
        Ok(())
    }
}

impl RoleMemberships {
    pub fn initial_catalog() -> Self {
        static INITIAL: LazyLock<RoleMemberships> = LazyLock::new(|| {
            let mut memberships = RoleMemberships::new();
            memberships
                .install_initial_grants(&RoleDefinitions::initial_catalog())
                .expect("bootstrap role memberships");
            memberships
        });
        INITIAL
            .clone()
            .into_mutation_budget(&MemoryBudget::new(usize::MAX))
    }

    /// The bootstrap script creates these rows through `GRANT`. A fresh 18.4 `pg_auth_members` supplies their assigned OIDs and grant options.
    pub fn install_initial_grants(&mut self, roles: &RoleDefinitions) -> Result<(), SQLError> {
        let bind = |declaration: PredefinedRole| {
            let role = declaration.identity.role_definition(roles).ok_or_else(|| {
                SQLError::Internal(format!("missing bootstrap role {}", declaration.name))
            })?;
            RoleBinding::from_definition(role)
        };
        let member = bind(PredefinedRole::MONITOR)?;
        let grantor = bind(PredefinedRole::BOOTSTRAP)?;
        for (oid, role) in [
            (10308, PredefinedRole::READ_ALL_SETTINGS),
            (10309, PredefinedRole::READ_ALL_STATS),
            (10310, PredefinedRole::STAT_SCAN_TABLES),
        ] {
            let membership = RoleMembership {
                oid,
                role: bind(role)?,
                member: member.clone(),
                grantor: grantor.clone(),
                admin_option: false,
                inherit_option: true,
                set_option: true,
            };
            if !self.contains_key(&membership.key()) {
                self.insert(membership.key(), membership)?;
            }
        }
        Ok(())
    }
}
