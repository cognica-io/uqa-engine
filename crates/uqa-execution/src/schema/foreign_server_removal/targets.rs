//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Foreign catalog deletion shares lifetime binding while SQL owns each object's diagnostics.

use super::{ForeignCatalogRemovalContext, SQLError};
use uqa_sql::catalog::{
    dependencies::{ObjectAddress, FOREIGN_SERVER_CLASS, FOREIGN_WRAPPER_CLASS},
    foreign_server::ForeignServerDefinition,
    foreign_wrapper::ForeignWrapperDefinition,
};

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
