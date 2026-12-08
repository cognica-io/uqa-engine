//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Foreign user mappings bind a server incarnation to a named role or PUBLIC.

use super::{
    foreign_server::ForeignServerReference,
    named_definitions::{
        sealed, CapturedDefinitions, DefinitionKey, DefinitionRegistry, StoredDefinition,
    },
    roles::RoleIdentity,
};
use crate::{ast::ForeignOptionChange, plan::copy::SyntaxProduction, SQLError};
use serde::{Deserialize, Serialize};
mod stored;
use uqa_core::memory::{Produced, ProductionControl};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserMappingKey {
    pub server: ForeignServerReference,
    pub role: Option<RoleIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserMapping {
    pub oid: u32,
    pub object_id: [u8; 16],
    pub revision: u64,
    pub options: Vec<(String, String)>,
}

pub type UserMappings = DefinitionRegistry<UserMappingKey, UserMapping>;
pub type CapturedUserMappings = CapturedDefinitions<UserMappingKey, UserMapping>;

impl UserMappings {
    /// Validate foreign keys and the unique OID index before publishing a restored generation.
    pub fn validate_references(
        &self,
        servers: &super::foreign_server::ForeignServers,
        roles: &super::roles::RoleDefinitions,
        cancellation: &uqa_core::CancellationToken,
    ) -> Result<(), SQLError> {
        let control = ProductionControl::new(self.budget(), cancellation, cancellation);
        super::work::inline(self.validate_references_with_work(servers, roles, &control, &mut ()))
    }

    /// Check the same relationships while yielding to the restore operation between rows.
    pub async fn validate_references_with_work(
        &self,
        servers: &super::foreign_server::ForeignServers,
        roles: &super::roles::RoleDefinitions,
        control: &ProductionControl<'_>,
        work: &mut (impl super::CatalogWork + Send),
    ) -> Result<(), SQLError> {
        use uqa_core::memory::ProductionMap;
        control.check()?;
        if self.is_empty() {
            return Ok(());
        }
        let mut server_oids = ProductionMap::new(*control);
        for server in servers.values() {
            work.checkpoint().await?;
            control.check()?;
            server_oids.insert_copy(server.metadata.object_id, server.metadata.oid)?;
        }
        let mut known_roles = ProductionMap::new(*control);
        for role in roles.values() {
            work.checkpoint().await?;
            control.check()?;
            known_roles.insert_copy(role.identity(), ())?;
        }
        let mut oids = ProductionMap::new(*control);
        let mut objects = ProductionMap::new(*control);
        let mut users_and_servers = ProductionMap::new(*control);
        for (key, row) in self {
            work.checkpoint().await?;
            control.check()?;
            // A validator can remove its original server. Only a surviving incarnation can contradict the recorded OID.
            if server_oids
                .get(&key.server.object_id)
                .is_some_and(|oid| *oid != key.server.oid)
            {
                return Err(SQLError::Internal(
                    "user mapping disagrees with its live server incarnation".into(),
                ));
            }
            if key
                .role
                .is_some_and(|role| known_roles.get(&role).is_none())
            {
                return Err(SQLError::Internal(
                    "user mapping references a missing role incarnation".into(),
                ));
            }
            let tuple = (key.role.map_or(0, |role| role.oid), key.server.oid);
            if users_and_servers.insert_copy(tuple, ())?.is_some()
                || oids.insert_copy(row.oid, ())?.is_some()
                || objects.insert_copy(row.object_id, ())?.is_some()
            {
                return Err(SQLError::Internal("duplicate user mapping identity".into()));
            }
        }
        Ok(())
    }
}

impl UserMappingKey {
    /// `pg_user_mappings` exposes another role's options only to a superuser. PUBLIC options follow ownership of the server.
    pub fn options_visible(
        &self,
        server: &super::foreign_server::ForeignServerDefinition,
        current: &super::roles::RoleReference,
        roles: &super::roles::RoleDefinitions,
        memberships: &dyn super::roles::RoleMembershipCatalog,
    ) -> bool {
        use super::roles::{identity::RoleSubject, memberships::role_is_superuser, role_inherits};
        if role_is_superuser(roles, current) {
            return true;
        }
        let inherits_owner = role_inherits(roles, memberships, current, &server.metadata.owner);
        match self.role {
            None => inherits_owner,
            Some(mapped) => {
                current
                    .role_definition(roles)
                    .is_some_and(|role| role.identity() == mapped)
                    && (inherits_owner
                        || crate::schema::foreign_servers::usage_allowed(
                            &server.metadata.owner,
                            server.metadata.usage_acl.as_deref(),
                            current,
                            roles,
                            memberships,
                        ))
            }
        }
    }
}

impl UserMapping {
    pub fn validate_entry(
        &self,
        key: &UserMappingKey,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        use crate::catalog::oids::FIRST_NORMAL_OBJECT_ID;
        if self.oid < FIRST_NORMAL_OBJECT_ID
            || self.object_id == [0; 16]
            || self.revision == 0
            || key.server.oid < FIRST_NORMAL_OBJECT_ID
            || key.server.object_id == [0; 16]
            || key.role.is_some_and(|role| !role.is_valid())
        {
            return Err(SQLError::Internal(
                "invalid user mapping identity or revision".into(),
            ));
        }
        let budget = control.budget().ok_or_else(|| {
            SQLError::Internal("user mapping validation requires a budget".into())
        })?;
        let mut names = uqa_core::memory::BudgetedMap::new(budget);
        for (name, value) in &self.options {
            control.check()?;
            if name.is_empty()
                || name.contains(['\0', '='])
                || value.contains('\0')
                || names.insert(name.as_str(), ())?.is_some()
            {
                return Err(SQLError::Internal(
                    "invalid or duplicate user mapping option".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn new(
        oid: u32,
        object_id: [u8; 16],
        options: &[(String, String)],
    ) -> Result<Self, SQLError> {
        Ok(Self {
            oid,
            object_id,
            revision: 1,
            options: crate::schema::foreign_servers::ordered_creation_options(options)?,
        })
    }

    /// Keep the original mapping identity and apply the options in statement order.
    pub fn altered(&self, changes: &[ForeignOptionChange]) -> Result<Self, SQLError> {
        let options = crate::schema::foreign_servers::alter_ordered_options(
            self.options
                .iter()
                .map(|(name, value)| Ok((name.as_str(), value.as_str()))),
            changes,
        )?;
        let revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| SQLError::Internal("user mapping revision exhausted".into()))?;
        Ok(Self {
            oid: self.oid,
            object_id: self.object_id,
            revision,
            options,
        })
    }
}

impl sealed::Key for UserMappingKey {}
impl DefinitionKey for UserMappingKey {
    type View = Self;
    fn payload_bytes(&self) -> usize {
        0
    }
}

impl sealed::Definition for UserMapping {}
impl StoredDefinition<UserMappingKey> for UserMapping {
    fn is_temporary(&self, _: &UserMappingKey) -> bool {
        false
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        let output = SyntaxProduction::new(*control);
        let options = output.take(super::definition_capture::foreign::options(
            self.options.iter().map(|(name, value)| (name, value)),
            control,
        )?);
        output.finish(Self {
            oid: self.oid,
            object_id: self.object_id,
            revision: self.revision,
            options,
        })
    }
}
