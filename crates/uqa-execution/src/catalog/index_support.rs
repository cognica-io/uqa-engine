//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transactional definition and removal of index support objects.

mod alteration;
pub(crate) use alteration::relocate_member;
mod changes;
mod creation;
mod lookup;
pub(crate) use lookup::{annotation, description, index_class_name, visible};
mod members;
pub mod persistence;

use super::{
    namespaces::{ownership::SchemaObjectOwnership, schema_name},
    type_support::{error, TypeSupportContext},
};
pub(crate) use alteration::reassign;
pub(crate) use changes::remove;
use changes::Changes;
use lookup::{label, Lookup};
use std::num::NonZeroU32;
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    ast::{
        IndexSupportAction as Action, IndexSupportCommand, IndexSupportDrop,
        IndexSupportKind as Kind,
    },
    catalog::{
        dependencies::ObjectAddress,
        index::operator_families::declared::{IndexSupport, StoredIndexSupport, SupportObject},
    },
    SQLError, SQLNotice,
};

fn oid(value: impl TryInto<u32>) -> Result<NonZeroU32, SQLError> {
    value
        .try_into()
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| SQLError::Internal("invalid index support identity".into()))
}

impl TypeSupportContext<'_> {
    pub fn execute_index_support(&self, ddl: &IndexSupportCommand) -> Result<(), SQLError> {
        self.types.writer.prepare_writer()?;
        if let Action::Drop(options) = &ddl.action {
            return self.drop_index_support(ddl, options);
        }
        let target = Lookup::target(&ddl.target)?;
        let view = self.catalog.catalog_read_view();
        let mut changes = Changes::new(self.publication);
        match &ddl.action {
            Action::CreateFamily | Action::CreateClass(_) => {
                self.create_index_support(&target, &ddl.action, &mut changes)?;
            }
            action => {
                let identity = target.resolve(&self.catalog, &view)?;
                let address = ObjectAddress::whole(target.kind.catalog_class(), identity.oid);
                match action {
                    Action::OwnerTo(spec) => {
                        let creator = &self.types.creation;
                        return reassign(
                            &self.catalog,
                            creator,
                            self.publication,
                            address,
                            &creator.bind_replacement_owner(spec)?,
                        );
                    }
                    Action::Add(items) => {
                        self.require_support_admin(Kind::Family, "alter")?;
                        let members =
                            self.prepare_members(target.method, oid(identity.oid)?, None, items)?;
                        self.install_members(&mut changes, None, members)?;
                    }
                    Action::Remove(items) => {
                        self.require_support_admin(Kind::Family, "alter")?;
                        return self.drop_members(&target, oid(identity.oid)?, items);
                    }
                    Action::Rename(_) | Action::SetSchema(_) => {
                        let schema = schema_name(&view, oid(identity.namespace)?)?;
                        SchemaObjectOwnership {
                            kind: label(target.kind),
                            name: identity.name,
                            schema: &schema,
                            owner: identity.owner,
                        }
                        .require_owner(
                            &self.catalog,
                            identity.name,
                            false,
                            &ProductionControl::uncontrolled(),
                        )?;
                        self.alter_index_support(&target, address, action, &mut changes)?;
                    }
                    _ => unreachable!("handled by creation or deletion"),
                }
            }
        }
        changes.publish();
        Ok(())
    }

    fn require_support_admin(&self, kind: Kind, operation: &str) -> Result<(), SQLError> {
        let view = self.catalog.catalog_read_view();
        if !uqa_sql::catalog::roles::memberships::role_is_superuser(
            &view.snapshot().definitions.roles,
            &self.types.creation.names.current_role(),
        ) {
            return Err(error(
                "42501",
                format!("must be superuser to {operation} an {}", label(kind)),
            ));
        }
        Ok(())
    }

    fn drop_index_support(
        &self,
        ddl: &IndexSupportCommand,
        options: &IndexSupportDrop,
    ) -> Result<(), SQLError> {
        let target = Lookup::target(&ddl.target)?;
        crate::schema::deletion::perform_deletion(
            &self.deletion.catalog_removal_context(),
            |_| {
                let view = self.catalog.catalog_read_view();
                let selected = target.resolve(&self.catalog, &view);
                let row = match selected {
                    Ok(row) => row,
                    Err(SQLError::Routine { sqlstate, message })
                        if options.if_exists && matches!(sqlstate.as_str(), "42704" | "3F000") =>
                    {
                        self.types
                            .notices
                            .notice(SQLNotice::notice(format!("{message}, skipping")));
                        return Ok(Vec::new());
                    }
                    Err(e) => return Err(e),
                };
                let schema = schema_name(&view, oid(row.namespace)?)?;
                SchemaObjectOwnership {
                    kind: label(ddl.target.kind),
                    name: row.name,
                    schema: &schema,
                    owner: row.owner,
                }
                .require_owner(
                    &self.catalog,
                    row.name,
                    true,
                    &ProductionControl::uncontrolled(),
                )?;
                Ok(vec![ObjectAddress::whole(
                    ddl.target.kind.catalog_class(),
                    row.oid,
                )])
            },
            options.cascade,
        )
    }
}
