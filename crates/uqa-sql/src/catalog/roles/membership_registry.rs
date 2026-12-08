//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A database-local authorization graph over the stored `pg_auth_members` rows.
//! The database owner is supplied by the database authority at the snapshot boundary. Its implicit membership is never a grant tuple.

use super::{CapturedRoleMemberships, RoleIdentity, RoleMembership, RoleMembershipKey};
use crate::catalog::named_definitions::{DefinitionIter, DefinitionRegistry};
use crate::{catalog::security::database::BoundDatabaseSecurity, SQLError};
use serde::{Deserialize, Serialize};
use std::ops::{Deref, DerefMut};
use uqa_core::memory::{MemoryBudget, Produced, ProductionControl, RetainedValue};

type Grants = DefinitionRegistry<RoleMembershipKey, RoleMembership>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RoleMemberships {
    grants: Grants,
    #[serde(skip, default = "initial_owner")]
    database_owner: RoleIdentity,
}

const fn initial_owner() -> RoleIdentity {
    BoundDatabaseSecurity::INITIAL_OWNER
}

impl Default for RoleMemberships {
    fn default() -> Self {
        Self::new()
    }
}
impl RoleMemberships {
    pub fn new() -> Self {
        Self {
            grants: Grants::new(),
            database_owner: initial_owner(),
        }
    }
    pub fn with_budget(memory: &MemoryBudget) -> Self {
        Self {
            grants: Grants::with_budget(memory),
            database_owner: initial_owner(),
        }
    }
    pub fn try_from_iter(
        values: impl IntoIterator<Item = (RoleMembershipKey, RoleMembership)>,
    ) -> Result<Self, SQLError> {
        Ok(Self {
            grants: Grants::try_from_iter(values)?,
            database_owner: initial_owner(),
        })
    }
    pub fn into_mutation_budget(self, memory: &MemoryBudget) -> Self {
        Self {
            grants: self.grants.into_mutation_budget(memory),
            ..self
        }
    }
    pub fn capture(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<CapturedRoleMemberships>, SQLError> {
        self.grants.capture(control)
    }
    pub fn database_owner(&self) -> RoleIdentity {
        self.database_owner
    }
    pub fn for_database(&self, owner: RoleIdentity) -> Self {
        Self {
            grants: self.grants.clone(),
            database_owner: owner,
        }
    }
    pub fn snapshot_for_database(
        mut grants: RetainedValue<Self>,
        owner: RoleIdentity,
    ) -> RetainedValue<Self> {
        if grants.database_owner != owner {
            RetainedValue::make_mut(&mut grants).database_owner = owner;
        }
        grants
    }
    pub(super) fn implicit_role(&self, member: RoleIdentity) -> Option<RoleIdentity> {
        (member == self.database_owner)
            .then_some(uqa_core::catalog_role::PredefinedRole::DATABASE_OWNER.identity)
    }
}

impl Deref for RoleMemberships {
    type Target = Grants;
    fn deref(&self) -> &Self::Target {
        &self.grants
    }
}
impl DerefMut for RoleMemberships {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.grants
    }
}
impl<'a> IntoIterator for &'a RoleMemberships {
    type Item = (&'a RoleMembershipKey, &'a RoleMembership);
    type IntoIter = DefinitionIter<'a, RoleMembershipKey, RoleMembership>;
    fn into_iter(self) -> Self::IntoIter {
        self.grants.iter()
    }
}
