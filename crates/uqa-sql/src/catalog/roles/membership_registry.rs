//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Inputs to role expansion. The grant table contains only explicit membership rows.

use super::RoleMemberships;
use crate::catalog::security::database::BoundDatabaseSecurity;
use std::ops::Deref;

/// The transaction's grant rows and, for a database backend, access to the current database tuple.
pub trait RoleMembershipCatalog {
    fn grants(&self) -> &RoleMemberships;
    fn current_database(&self) -> Option<&BoundDatabaseSecurity>;
}

/// A grant-only catalog has no current database, as in a backend that has not attached to a database.
impl RoleMembershipCatalog for RoleMemberships {
    fn grants(&self) -> &RoleMemberships {
        self
    }

    fn current_database(&self) -> Option<&BoundDatabaseSecurity> {
        None
    }
}

pub struct DatabaseRoleView<'a> {
    grants: &'a RoleMemberships,
    database: Option<&'a BoundDatabaseSecurity>,
}

impl RoleMemberships {
    pub fn for_database<'a>(
        &'a self,
        database: Option<&'a BoundDatabaseSecurity>,
    ) -> DatabaseRoleView<'a> {
        DatabaseRoleView {
            grants: self,
            database,
        }
    }
}

impl RoleMembershipCatalog for DatabaseRoleView<'_> {
    fn grants(&self) -> &RoleMemberships {
        self.grants
    }

    fn current_database(&self) -> Option<&BoundDatabaseSecurity> {
        self.database
    }
}

impl<T: Deref> RoleMembershipCatalog for T
where
    T::Target: RoleMembershipCatalog,
{
    fn grants(&self) -> &RoleMemberships {
        self.deref().grants()
    }

    fn current_database(&self) -> Option<&BoundDatabaseSecurity> {
        self.deref().current_database()
    }
}
