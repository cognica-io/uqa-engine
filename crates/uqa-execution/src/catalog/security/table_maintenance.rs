//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select maintenance targets and release catalog guards before reporting skipped tables.
use super::table_authorization::TableAuthorizationContext;
use crate::catalog::notices::CatalogNotices;
use uqa_sql::{
    catalog::{
        roles::{role_inherits, RoleMembershipCatalog},
        security::table::{role_has_privilege, TableACLPrivilege, TablePrivilegeCheck},
    },
    maintenance::MaintenanceCommand,
    SQLError,
};
pub struct TableMaintenanceContext<'a> {
    pub authorization: TableAuthorizationContext<'a>,
    pub notices: &'a dyn CatalogNotices,
}
impl TableMaintenanceContext<'_> {
    pub fn permits_maintenance(
        &self,
        name: &str,
        command: MaintenanceCommand,
    ) -> Result<bool, SQLError> {
        let (name, table) = self.authorization.bound_table_for_security(name)?;
        let allowed = {
            let current = self.authorization.names.current_role();
            let bound = table.security();
            let roles = self.authorization.roles.role_definitions();
            let grants = self.authorization.roles.role_memberships();
            let security = bound.resolve(&roles).map_err(SQLError::Internal)?;
            // The engine table registry contains relations of the connected database.
            (!matches!(command, MaintenanceCommand::Cluster)
                && grants
                    .current_database()
                    .is_some_and(|db| role_inherits(&roles, &grants, &current, &db.role_owner)))
                || role_has_privilege(
                    &security,
                    &current,
                    TablePrivilegeCheck {
                        privilege: TableACLPrivilege::Maintain,
                        grant_option: false,
                    },
                    &roles,
                    &grants,
                )
        };
        if !allowed {
            self.notices.notice(command.permission_warning(&name.name));
        }
        Ok(allowed)
    }
}
