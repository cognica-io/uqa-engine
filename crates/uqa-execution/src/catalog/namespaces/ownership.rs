//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Owner and namespace checks for independent, schema-qualified catalog objects.

use crate::{
    catalog::context::CatalogContext, schema::namespaces::relations::RelationCreationContext,
};
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    catalog::{
        roles::{
            identity::RoleBinding,
            memberships::{role_inherits_with_control, role_is_superuser},
            require_set_role, RoleIdentity,
        },
        security::{ownership::require_relation_ownership, schema::SchemaACLPrivilege},
    },
    SQLError,
};

pub(crate) struct SchemaObjectOwnership<'a> {
    pub kind: &'static str,
    pub schema: &'a str,
    pub name: &'a str,
    pub owner: RoleIdentity,
}

impl SchemaObjectOwnership<'_> {
    pub(crate) fn require_owner(
        &self,
        catalog: &CatalogContext<'_>,
        display: &str,
        schema_owner_may_drop: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let view = catalog.catalog_read_view();
        let definitions = &view.snapshot().definitions;
        let current = catalog.current_role();
        let owns = |owner: &RoleIdentity| {
            role_inherits_with_control(&definitions.roles, definitions, &current, owner, control)
        };
        if owns(&self.owner)? {
            return Ok(());
        }
        if schema_owner_may_drop {
            if let Some(schema) = catalog.schema_security_for_privilege(self.schema) {
                if owns(&schema.role_owner)? {
                    return Ok(());
                }
            }
        }
        require_relation_ownership(display, self.kind, false)
    }

    pub(crate) fn require_transfer(
        &self,
        catalog: &CatalogContext<'_>,
        creation: &RelationCreationContext<'_>,
        new_owner: &RoleBinding,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let view = catalog.catalog_read_view();
        let definitions = &view.snapshot().definitions;
        let current = catalog.current_role();
        if role_is_superuser(&definitions.roles, &current) {
            return Ok(());
        }
        self.require_owner(catalog, self.name, false, control)?;
        require_set_role(
            &definitions.roles,
            definitions,
            &current,
            new_owner.require_name(&definitions.roles)?,
        )?;
        super::require_schema_privilege_with_control(
            &view,
            &creation.state.temporary_schema_name(),
            self.schema,
            &new_owner.identity(),
            SchemaACLPrivilege::Create,
            control,
        )
    }
}
