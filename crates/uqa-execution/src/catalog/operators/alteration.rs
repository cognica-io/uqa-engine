//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! ALTER OPERATOR and REASSIGN OWNED use the same catalog mutations as extension relocation.

use super::{
    changes::{Link, OperatorChanges},
    creation::LinkMode,
    error, relocate_member,
    type_support::{TypeSupportContext, TypeSupportPublication},
    CatalogContext, StoredOperator,
};
use crate::{
    catalog::namespaces::{ownership::SchemaObjectOwnership, schema_name},
    schema::namespaces::relations::RelationCreationContext,
};
use uqa_core::{memory::ProductionControl, RelationIdentity};
use uqa_sql::{
    ast::{AlterOperator, AlterOperatorAction as Action, OperatorAttribute as Attribute},
    catalog::{
        operators::declared::{OperatorProperties, JOIN_ARGUMENTS, RESTRICTION_ARGUMENTS},
        roles::identity::RoleBinding,
    },
    SQLError,
};

pub(super) fn cannot_change(name: &str) -> SQLError {
    error(
        "42P13",
        format!(r#"operator attribute "{name}" cannot be changed if it has already been set"#),
    )
}

fn replace_flag(current: &mut bool, requested: Option<bool>, name: &str) -> Result<(), SQLError> {
    if let Some(requested) = requested {
        if *current && !requested {
            return Err(cannot_change(name));
        }
        *current = requested;
    }
    Ok(())
}

fn writable(changes: &OperatorChanges<'_>, oid: u32) -> Result<StoredOperator, SQLError> {
    changes
        .next
        .get(&oid)
        .copied()
        .ok_or_else(|| error("42501", "cannot change a system operator"))
}

pub(crate) fn reassign(
    catalog: &CatalogContext<'_>,
    creation: &RelationCreationContext<'_>,
    publication: &dyn TypeSupportPublication,
    oid: u32,
    recipient: &RoleBinding,
) -> Result<(), SQLError> {
    let mut changes = OperatorChanges::new(publication);
    let mut row = writable(&changes, oid)?;
    if row.owner == recipient.identity() {
        return Ok(());
    }
    let schema = schema_name(&catalog.catalog_read_view(), row.namespace)?;
    SchemaObjectOwnership {
        kind: "operator",
        schema: &schema,
        name: row.symbol.as_str(),
        owner: row.owner,
    }
    .require_transfer(
        catalog,
        creation,
        recipient,
        &ProductionControl::uncontrolled(),
    )?;
    row.owner = recipient.identity();
    changes.write(row)?;
    changes.publish();
    Ok(())
}

impl TypeSupportContext<'_> {
    pub fn alter_operator(&self, ddl: &AlterOperator) -> Result<(), SQLError> {
        self.types.writer.prepare_writer()?;
        let creator = &self.types.creation;
        let target = &ddl.target;
        let args = self.arguments(target, false)?;
        let view = self.catalog.catalog_read_view();
        let row = self.selected_operator(&view, &target.name, args)?;
        if let Action::OwnerTo(spec) = &ddl.action {
            return reassign(
                &self.catalog,
                creator,
                self.publication,
                row.oid,
                &creator.bind_replacement_owner(spec)?,
            );
        }
        self.require_operator_owner(row.owner, row.name)?;
        let mut changes = OperatorChanges::new(self.publication);
        let mut definition = writable(&changes, row.oid)?;
        match &ddl.action {
            Action::SetSchema(name) => {
                let source = schema_name(&view, definition.namespace)?;
                let destination =
                    creator.relocation_target(&RelationIdentity::new(name, row.name))?;
                if destination.schema == source {
                    return Ok(());
                }
                uqa_sql::schema::namespaces::check_set_namespace(
                    &source,
                    &destination.schema,
                    false,
                    &creator.state.temporary_schema_name(),
                )?;
                relocate_member(
                    &self.catalog,
                    self.publication,
                    row.oid,
                    &source,
                    &destination.schema,
                )?;
            }
            Action::Set(options) => {
                self.modify_operator(&mut changes, &mut definition, options)?;
                changes.write(definition)?;
                changes.publish();
            }
            Action::OwnerTo(_) => unreachable!("owner changes are shared with REASSIGN OWNED"),
        }
        Ok(())
    }

    fn modify_operator(
        &self,
        changes: &mut OperatorChanges<'_>,
        row: &mut StoredOperator,
        attributes: &[Attribute],
    ) -> Result<(), SQLError> {
        let (mut merges, mut hashes) = (None, None);
        let (mut restriction, mut join) = (None, None);
        let (mut commutator, mut negator) = (None, None);
        for attribute in attributes {
            match attribute {
                Attribute::Restriction(value) => restriction = Some(value.as_deref()),
                Attribute::Join(value) => join = Some(value.as_deref()),
                Attribute::Merges(value) => merges = Some(*value),
                Attribute::Hashes(value) => hashes = Some(*value),
                Attribute::Commutator(name) => commutator = Some(name),
                Attribute::Negator(name) => negator = Some(name),
            }
        }
        if let Some(name) = commutator {
            row.links.commutator =
                Some(self.link(changes, row, name, Link::Commutator, LinkMode::Alter)?);
        }
        if let Some(name) = negator {
            row.links.negator =
                Some(self.link(changes, row, name, Link::Negator, LinkMode::Alter)?);
        }
        let mut properties = row
            .implementation
            .map(OperatorProperties::from)
            .unwrap_or_default();
        if let Some(name) = restriction {
            properties.restriction =
                self.estimator(name, &RESTRICTION_ARGUMENTS, &mut row.temporary)?;
        }
        if let Some(name) = join {
            properties.join = self.estimator(name, &JOIN_ARGUMENTS, &mut row.temporary)?;
        }
        replace_flag(&mut properties.merges, merges, "merges")?;
        replace_flag(&mut properties.hashes, hashes, "hashes")?;
        if let Some(body) = row.implementation.as_mut() {
            body.restriction = properties.restriction;
            body.join = properties.join;
            body.merges = properties.merges;
            body.hashes = properties.hashes;
        } else {
            // A shell has no result type and can retain a reciprocal link from another definition.
            properties.validate(row.arguments, None, super::OperatorLinks::default())?;
        }
        Ok(())
    }
}
