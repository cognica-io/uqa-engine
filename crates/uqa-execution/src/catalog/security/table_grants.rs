//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apply table-shaped privilege commands while preserving authorization guards and persistence/publication order.
mod authority;
pub mod context;
mod drop_owned;
mod locking;
mod targets;
mod tuples;
mod updates;
pub use context::{TableGrantContext, TableGrantInputs};
mod parameters;
mod prepared;
use super::roles::{
    dependencies::{prepare_role_dependencies, RoleDependencyCandidate},
    locking::RoleLockContext,
};
use uqa_sql::catalog::resolution::RelationKind;
use uqa_sql::catalog::security::acl_command::ACLCommandRoles;
use uqa_sql::{
    ast::{
        GrantSequenceStmt, GrantSequenceTarget, GrantTableStmt, SequenceRevokeBehavior,
        TableRevokeBehavior,
    },
    catalog::security::table_grants::{table_sequence_privileges, ResolvedTableGrantTarget},
    SQLError,
};
pub fn grant_table_privileges(
    inputs: &dyn TableGrantInputs,
    statement: &GrantTableStmt,
    grants: &mut crate::catalog::extensions::privileges::GrantTargets,
) -> Result<(), SQLError> {
    inputs
        .table_grant_context()
        .grant_table_privileges(statement, grants)
}
impl TableGrantContext<'_> {
    pub fn grant_table_privileges(
        &self,
        statement: &GrantTableStmt,
        grants: &mut crate::catalog::extensions::privileges::GrantTargets,
    ) -> Result<(), SQLError> {
        use uqa_sql::{
            ast::GrantTableTarget,
            catalog::security::table_grants::targets::bind_named_table_grants,
        };
        let targets = match &statement.target {
            GrantTableTarget::Relations { names } => {
                bind_named_table_grants(self.resolution, names)?
            }
            GrantTableTarget::AllTablesInSchemas { schemas } => {
                self.resolve_all_tables_in_schemas(schemas)?
            }
            GrantTableTarget::Parameters { names } => {
                return self.grant_parameters(statement, names)
            }
            GrantTableTarget::LargeObjects { oid_literals } => {
                return self
                    .large_objects
                    .grant(statement, oid_literals, self.locks, self.notices)
            }
        };
        let mut command_roles = ACLCommandRoles::default();
        let targets = locking::lock_targets(self, statement, &mut command_roles, targets)?;
        let role_locks = RoleLockContext {
            roles: self.roles,
            session: self.shared_locks,
        };
        let RoleDependencyCandidate {
            roles,
            memberships,
            value,
            ..
        } = prepare_role_dependencies(
            &role_locks,
            || self.writer.prepare_writer(),
            || prepared::prepare(self, statement, &targets, &mut command_roles),
        )?;
        for update in &value.acl_updates {
            grants.relation(&update.relation, update.column.as_deref());
        }
        let (changed, notices) = self.publish_acl_updates(value)?;
        drop(memberships);
        drop(roles);
        self.grant_table_syntax_sequence_privileges(
            statement,
            &targets,
            &mut command_roles,
            grants,
        )?;
        for notice in notices {
            self.notices.notice(notice);
        }
        if changed {
            self.changes.table_catalog_changed();
            self.changes.catalog_registry_changed();
        }
        Ok(())
    }

    fn publish_acl_updates(
        &self,
        value: prepared::PreparedTableGrant<'_>,
    ) -> Result<(bool, Vec<uqa_sql::SQLNotice>), SQLError> {
        let prepared::PreparedTableGrant {
            updates,
            view_updates,
            views,
            foreign_updates,
            system_updates,
            system,
            acl_updates,
            notices,
        } = value;
        let mut foreign = self.foreign.foreign_catalog();
        for (relation, security) in &foreign_updates {
            foreign.replace_security(relation, security.clone())?;
        }
        for update in &acl_updates {
            update.persist(self.acls).map_err(|error| {
                SQLError::Internal(format!("persist relation ACL tuple: {error}"))
            })?;
        }
        for update in &system_updates {
            update.persist(self.catalog).map_err(|error| {
                SQLError::Internal(format!("persist system relation privileges: {error}"))
            })?;
        }
        let table_changed = !updates.is_empty();
        for (_, table, security) in updates {
            table.security_write().clone_from(&security);
            self.changes.prepared_catalog_changed(
                crate::statement::prepared::invalidation::PreparedCatalogChange::Relation(
                    table.relation_oid(),
                ),
            );
        }
        let view_changed = !view_updates.is_empty();
        if let Some(next) = views {
            **self.views.views_write() = next;
            for (_, view) in view_updates {
                self.changes.prepared_catalog_changed(
                    crate::statement::prepared::invalidation::PreparedCatalogChange::Relation(
                        view.relation_oids().relation,
                    ),
                );
            }
        }
        let foreign_changed = !foreign_updates.is_empty();
        if foreign_changed {
            self.foreign.publish_foreign_catalog(foreign);
            for (relation, _) in foreign_updates {
                self.changes.prepared_relation_changed(&relation);
            }
        }
        let system_changed = system.is_some();
        if let Some(prepared::SystemPrivilegeCandidate { mut registry, next }) = system {
            **registry = next;
        }
        Ok((
            table_changed || view_changed || foreign_changed || system_changed,
            notices,
        ))
    }
    fn grant_table_syntax_sequence_privileges(
        &self,
        statement: &GrantTableStmt,
        targets: &[ResolvedTableGrantTarget],
        command_roles: &mut ACLCommandRoles,
        grants: &mut crate::catalog::extensions::privileges::GrantTargets,
    ) -> Result<(), SQLError> {
        let sequence_names = targets
            .iter()
            .filter(|target| target.kind == RelationKind::Sequence)
            .map(|target| target.name.clone())
            .collect::<Vec<_>>();
        if !sequence_names.is_empty() {
            let (sequence_privileges, has_inapplicable) =
                table_sequence_privileges(&statement.privileges)?;
            if has_inapplicable {
                for target in targets
                    .iter()
                    .filter(|target| target.kind == RelationKind::Sequence)
                {
                    self.notices.notice(
                        uqa_sql::SQLNotice::warning(format!(
                            "sequence \"{}\" only supports USAGE, SELECT, and UPDATE privileges",
                            target.relation.name
                        ))
                        .with_sqlstate("0LP01"),
                    );
                }
            }
            if !sequence_privileges.is_empty() {
                self.sequences.grant_sequence_privileges_with_roles(
                    &GrantSequenceStmt {
                        is_grant: statement.is_grant,
                        grant_option: statement.grant_option,
                        grant_option_only: statement.grant_option_only,
                        privileges: sequence_privileges,
                        target: GrantSequenceTarget::Sequences {
                            names: sequence_names,
                        },
                        grantees: statement.grantees.clone(),
                        grantor: statement.grantor.clone(),
                        revoke_behavior: if statement.revoke_behavior
                            == TableRevokeBehavior::Cascade
                        {
                            SequenceRevokeBehavior::Cascade
                        } else {
                            SequenceRevokeBehavior::Restrict
                        },
                    },
                    command_roles,
                    grants,
                )?;
            }
        }
        Ok(())
    }
}
