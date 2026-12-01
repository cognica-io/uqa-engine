//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared foreign catalog targets for definition, privilege and dependency changes.

use super::{
    foreign_creation::ForeignCreationRegistry,
    foreign_server_removal::ForeignCatalogRemovalContext,
    publication::dependencies::CatalogPublicationChanges,
};
use std::borrow::Cow;
use uqa_sql::catalog::{
    dependencies::{ObjectAddress, FOREIGN_SERVER_CLASS, FOREIGN_WRAPPER_CLASS},
    foreign_server::ForeignServerDefinition,
    foreign_wrapper::ForeignWrapperDefinition,
};
use uqa_sql::{ast::ObjectAclEntry, catalog::roles::RoleIdentity, SQLError};
use uqa_storage::CatalogFacade;

pub(in crate::schema) enum ForeignTarget {
    Server(ForeignServerDefinition),
    Wrapper(ForeignWrapperDefinition),
}

impl ForeignTarget {
    pub fn lookup(
        kind: uqa_sql::ast::ForeignUsageTarget,
        registry: &dyn crate::catalog::foreign::reads::ForeignRegistryReads,
        name: &str,
    ) -> Option<ForeignTarget> {
        match kind {
            uqa_sql::ast::ForeignUsageTarget::Server => registry
                .servers()
                .get(name)
                .cloned()
                .map(ForeignTarget::Server),
            uqa_sql::ast::ForeignUsageTarget::DataWrapper => registry
                .wrappers()
                .get(name)
                .cloned()
                .map(ForeignTarget::Wrapper),
        }
    }

    pub fn address(&self) -> ObjectAddress {
        match self {
            Self::Server(server) => ObjectAddress::whole(FOREIGN_SERVER_CLASS, server.metadata.oid),
            Self::Wrapper(wrapper) => {
                ObjectAddress::whole(FOREIGN_WRAPPER_CLASS, wrapper.identity.oid)
            }
        }
    }

    pub fn incarnation(&self) -> [u8; 16] {
        match self {
            Self::Server(server) => server.metadata.object_id,
            Self::Wrapper(wrapper) => wrapper.identity.object_id,
        }
    }

    pub fn usage_acl(&self) -> (RoleIdentity, Option<Cow<'_, [ObjectAclEntry]>>) {
        match self {
            Self::Server(server) => (
                server.metadata.owner,
                server.metadata.usage_acl.as_deref().map(Cow::Borrowed),
            ),
            Self::Wrapper(wrapper) => (wrapper.owner, wrapper.catalog_usage_acl()),
        }
    }

    pub fn set_usage_acl(&mut self, acl: Option<Vec<ObjectAclEntry>>) -> Result<(), SQLError> {
        match self {
            Self::Server(server) => {
                server.metadata.advance_revision()?;
                server.metadata.usage_acl = acl;
            }
            Self::Wrapper(wrapper) => wrapper.usage_acl = acl,
        }
        Ok(())
    }

    pub fn publish(
        self,
        registry: &dyn ForeignCreationRegistry,
        catalog: Option<&dyn CatalogFacade>,
        changes: &dyn CatalogPublicationChanges,
    ) -> Result<(), SQLError> {
        match self {
            Self::Server(server) => {
                let name = server.name.clone();
                let mut next = registry.servers().clone();
                next.insert(name.clone(), server)?;
                if let Some(catalog) = catalog {
                    crate::catalog::foreign::servers::persist(catalog, &next[&name]).map_err(
                        |error| SQLError::Internal(format!("foreign server catalog: {error}")),
                    )?;
                }
                **registry.servers_write() = next;
            }
            Self::Wrapper(wrapper) => {
                let name = wrapper.name.clone();
                let mut next = registry.wrappers().clone();
                next.insert(name.clone(), wrapper)?;
                if let Some(catalog) = catalog {
                    crate::catalog::foreign::wrappers::persist(catalog, &next[&name]).map_err(
                        |error| SQLError::Internal(format!("foreign-wrapper catalog: {error}")),
                    )?;
                }
                **registry.wrappers_write() = next;
            }
        }
        changes.catalog_registry_changed();
        Ok(())
    }

    pub fn ensure_authority(
        &self,
        context: &ForeignCatalogRemovalContext<'_>,
    ) -> Result<(), SQLError> {
        match self {
            Self::Server(server) => uqa_sql::schema::foreign_servers::require_owner(
                server,
                context.session,
                context.roles,
            ),
            Self::Wrapper(wrapper) => uqa_sql::schema::foreign_wrappers::ensure_drop_authority(
                wrapper,
                context.session,
                context.roles,
            ),
        }
    }
}
