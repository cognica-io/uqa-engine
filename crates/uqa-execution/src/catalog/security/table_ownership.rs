//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transfer table ownership after authorization, saving sequences before table publication.
use super::{
    roles::dependencies::{prepare_role_owner, RoleDependencyCandidate},
    table_grants::context::TableSecurityWrite,
    table_inquiry::TablePrivilegeState,
};
use crate::schema::{
    namespaces::SchemaStatementWriter,
    publication::dependencies::CatalogPublicationChanges,
    relation_alteration::{RelationOwnerAction, RoleTransferContext},
    sequences::role_ownership::{
        table_owned_sequence_owner_updates, OwnedSequenceSecurityCatalog,
        SequenceSecurityPublication,
    },
};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{ColumnDef, RelationPersistence, TableConstraintSet},
    catalog::roles::identity::RoleBinding,
    catalog::security::{
        ownership::OwnerChangeAuthority, table::rewrite_acl_owner, BoundTableSecurity,
    },
    SQLError,
};
use uqa_storage::StorageBackendResult;
pub struct TableOwnerSchema {
    pub columns: Vec<ColumnDef>,
    pub constraints: TableConstraintSet,
}
pub trait TableOwnerState: TablePrivilegeState {
    fn object_id(&self) -> [u8; 16];
    fn persistence(&self) -> RelationPersistence;
    fn schema(&self) -> TableOwnerSchema;
    fn persist_schema(
        &self,
        name: &str,
        schema: &TableOwnerSchema,
        security: &BoundTableSecurity,
    ) -> StorageBackendResult<()>;
    fn security_write(&self) -> TableSecurityWrite<'_>;
}
pub trait TableOwnerRegistry {
    fn table(&self, relation: &RelationIdentity) -> Option<Box<dyn TableOwnerState + '_>>;
}
pub struct TableOwnershipContext<'a> {
    pub tuples: &'a dyn crate::catalog::identity::tuple_heap::RelationTupleAllocator,
    pub writer: &'a dyn SchemaStatementWriter,
    pub tables: &'a dyn TableOwnerRegistry,
    pub roles: RoleTransferContext<'a>,
    pub owned_sequences: &'a dyn OwnedSequenceSecurityCatalog,
    pub sequences: &'a dyn SequenceSecurityPublication,
    pub changes: &'a dyn CatalogPublicationChanges,
}
impl TableOwnershipContext<'_> {
    pub fn alter_table_role_owner(
        &self,
        name: &str,
        requested_owner: &uqa_sql::ast::RoleSpecification,
    ) -> Result<(), SQLError> {
        // The ALTER entry retains the table lock; bind the new owner from the catalog current after that wait.
        self.roles.locks.refresh_shared_catalog()?;
        let owner = self.roles.bind(requested_owner)?;
        let relation = RelationIdentity::from_legacy_name(name)
            .map_err(|error| SQLError::Internal(format!("resolve table `{name}`: {error}")))?;
        self.change_owner(&relation, &owner, RelationOwnerAction::Alter)
    }

    pub(crate) fn change_owner(
        &self,
        relation: &RelationIdentity,
        owner: &RoleBinding,
        action: RelationOwnerAction,
    ) -> Result<(), SQLError> {
        let name = relation.qualified_name();
        let current_user = self.roles.session.current_role();
        let RoleDependencyCandidate {
            roles,
            memberships,
            value,
            ..
        } = prepare_role_owner(
            self.roles.lock_context(),
            owner,
            || self.writer.prepare_writer(),
            |roles, memberships, new_owner| {
                let table = self
                    .tables
                    .table(relation)
                    .ok_or_else(|| SQLError::Internal(format!("table `{name}` disappeared")))?;
                let mut security = table
                    .security()
                    .resolve(roles)
                    .map_err(SQLError::Internal)?;
                if security.role_owner == new_owner {
                    return Ok(None);
                }
                let authority = OwnerChangeAuthority {
                    roles,
                    memberships,
                    current_user: &current_user,
                    new_owner,
                };
                action.authorize(
                    &authority,
                    self.roles.schemas,
                    &security.role_owner,
                    relation,
                    uqa_sql::catalog::resolution::RelationKind::Table,
                )?;
                rewrite_acl_owner(&mut security, new_owner);
                Ok(Some((
                    table,
                    BoundTableSecurity::bind(&security, roles).map_err(SQLError::Internal)?,
                )))
            },
        )?;
        let Some((table, mut table_security)) = value else {
            return Ok(());
        };
        place_owner_replacement(self.tuples, &table.security(), &mut table_security)?;

        let sequence_updates = table_owned_sequence_owner_updates(
            self.owned_sequences,
            table.object_id(),
            owner.require_name(&roles)?,
            &roles,
        )?;
        let mut sequence_catalog = self.sequences.sequence_catalog();
        for (sequence, security) in &sequence_updates {
            sequence_catalog.replace_security(sequence, security.clone())?;
        }
        for (sequence, security) in &sequence_updates {
            self.sequences
                .persist_security(&sequence.qualified_name(), sequence, security)?;
        }
        let schema = table.schema();
        table
            .persist_schema(&name, &schema, &table_security)
            .map_err(|error| SQLError::Internal(format!("persist table owner: {error}")))?;

        table.security_write().clone_from(&table_security);
        let sequence_changed = !sequence_updates.is_empty();
        if sequence_changed {
            self.sequences.publish_sequences(sequence_catalog);
        }
        let temporary = table.persistence() == RelationPersistence::Temporary;
        drop(table);
        drop(memberships);
        drop(roles);
        if sequence_changed {
            self.changes.catalog_registry_changed();
        }
        if temporary {
            self.changes.table_catalog_changed();
        }
        Ok(())
    }
}

/// Changing a relation owner replaces its catalog row and any attribute whose grantor or grantee changed. Allocate only after acquiring the final writer.
pub(crate) fn place_owner_replacement(
    tuples: &dyn crate::catalog::identity::tuple_heap::RelationTupleAllocator,
    previous: &BoundTableSecurity,
    next: &mut BoundTableSecurity,
) -> Result<(), SQLError> {
    use crate::catalog::identity::tuple_heap::RelationTupleKind;
    let mut locations = previous.tuple_locations.clone();
    locations.relation = Some(
        tuples
            .allocate_relation_tuple(RelationTupleKind::Relation)
            .map_err(|error| {
                crate::storage_errors::storage_error("replace relation owner", &error)
            })?,
    );
    for (column, acl) in &previous.column_acls {
        if next.column_acls.get(column) != Some(acl) {
            let location = tuples
                .allocate_relation_tuple(RelationTupleKind::Attribute)
                .map_err(|error| {
                    crate::storage_errors::storage_error("replace attribute owner grants", &error)
                })?;
            locations.columns.insert(column.clone(), location);
        }
    }
    next.tuple_locations = locations;
    Ok(())
}
