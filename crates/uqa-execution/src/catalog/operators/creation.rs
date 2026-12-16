//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve operator procedures by argument identities before publishing the new operator.

use super::{
    changes::{Link, OperatorChanges},
    error,
    type_support::{self, TypeSupportContext},
    CatalogReadView, OperatorArguments, OperatorImplementation, OperatorLinks, OperatorSymbol,
    StoredOperator,
};
use std::num::NonZeroU32;
use uqa_core::catalog_role::RoleIdentity;
use uqa_sql::{
    ast::{CreateOperator, OperatorName},
    catalog::{
        dependencies::OPERATOR_CLASS,
        operators::{
            declared::{JOIN_ARGUMENTS, RESTRICTION_ARGUMENTS},
            OperandType,
        },
        temporary_namespace::is_temporary_schema_name,
    },
    SQLError, SQLNotice,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LinkMode {
    Define,
    Alter,
}

struct Definition {
    symbol: OperatorSymbol,
    namespace: NonZeroU32,
    arguments: OperatorArguments,
    temporary: bool,
}

fn oid(value: impl TryInto<u32>) -> Result<NonZeroU32, SQLError> {
    value
        .try_into()
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| SQLError::Internal("invalid operator catalog identity".into()))
}

impl Definition {
    fn resolve(
        context: &TypeSupportContext<'_>,
        name: &OperatorName,
        arguments: OperatorArguments,
    ) -> Result<Self, SQLError> {
        let schema = context
            .types
            .creation
            .object_creation_namespace(name.schema.as_deref())?;
        let view = context.catalog.catalog_read_view();
        Ok(Self {
            symbol: OperatorSymbol::new(&name.symbol).ok_or_else(|| {
                error(
                    "42602",
                    format!("\"{}\" is not a valid operator name", name.symbol),
                )
            })?,
            namespace: oid(crate::catalog::projection::schema_object_oid(
                &view, &schema,
            ))?,
            temporary: is_temporary_schema_name(&schema),
            arguments,
        })
    }

    fn shell(
        &self,
        context: &TypeSupportContext<'_>,
        owner: RoleIdentity,
        edits: &OperatorChanges<'_>,
    ) -> Result<StoredOperator, SQLError> {
        let id = crate::catalog::identity::reserve_new_catalog_oid(
            context.types.identities.locks,
            OPERATOR_CLASS,
            "operator",
            |candidate| {
                let candidate = oid(candidate)?.get();
                Ok(edits.next.get(&candidate).is_some()
                    || context
                        .catalog
                        .catalog_read_view()
                        .operator_by_oid(candidate)
                        .is_some())
            },
        )?;
        Ok(StoredOperator {
            oid: oid(id)?,
            namespace: self.namespace,
            symbol: self.symbol,
            owner,
            arguments: self.arguments,
            links: OperatorLinks::default(),
            implementation: None,
            temporary: self.temporary,
        })
    }

    fn existing(&self, catalog: &CatalogReadView) -> Result<Option<StoredOperator>, SQLError> {
        let Some(previous) = catalog.operator_signature(
            i64::from(self.namespace.get()),
            self.symbol.as_str(),
            self.arguments,
        ) else {
            return Ok(None);
        };
        if previous.function != 0 {
            return Err(error(
                "42723",
                format!("operator {} already exists", self.symbol.as_str()),
            ));
        }
        let row = catalog
            .snapshot()
            .definitions
            .operators
            .get(&previous.oid)
            .ok_or_else(|| SQLError::Internal("missing operator shell".into()))?;
        Ok(Some(*row))
    }
}

impl TypeSupportContext<'_> {
    pub(super) fn estimator(
        &self,
        name: Option<&str>,
        inputs: &[i64],
        temporary: &mut bool,
    ) -> Result<Option<NonZeroU32>, SQLError> {
        let Some(name) = name else { return Ok(None) };
        let routine = type_support::operator_routine(self, name, inputs)?;
        if routine.selection.return_type != OperandType::Float8 as i64 {
            return Err(error(
                "42P17",
                format!("operator estimation function {name} must return type double precision"),
            ));
        }
        *temporary |= routine.temporary;
        oid(routine.oid).map(Some)
    }

    fn operator_implementation(
        &self,
        ddl: &CreateOperator,
        definition: &mut Definition,
    ) -> Result<OperatorImplementation, SQLError> {
        let name = ddl
            .function
            .as_deref()
            .ok_or_else(|| error("42P13", "operator function must be specified"))?;
        let input = definition.arguments;
        let signature = input.procedure_types();
        let routine = type_support::operator_routine(
            self,
            name,
            &signature[usize::from(input.left.is_none())..],
        )?;
        if routine.selection.returns_set {
            return Err(error("42P13", "operator function must not return a set"));
        }
        let result = oid(routine.selection.return_type)?;
        crate::catalog::security::type_inquiry::require_type_oid_usage(
            &self.catalog,
            result.get(),
        )?;
        definition.temporary |= routine.temporary;
        let restriction = self.estimator(
            ddl.restriction.as_deref(),
            &RESTRICTION_ARGUMENTS,
            &mut definition.temporary,
        )?;
        let join = self.estimator(
            ddl.join.as_deref(),
            &JOIN_ARGUMENTS,
            &mut definition.temporary,
        )?;
        Ok(OperatorImplementation {
            function: oid(routine.oid)?,
            result,
            restriction,
            join,
            hashes: ddl.hashes,
            merges: ddl.merges,
        })
    }

    pub fn create_operator(&self, ddl: &CreateOperator) -> Result<(), SQLError> {
        self.types.writer.prepare_writer()?;
        for option in &ddl.unrecognized {
            self.types.notices.notice(SQLNotice::warning(format!(
                "operator attribute \"{option}\" not recognized"
            )));
        }
        let arguments = self.arguments(&ddl.target, true)?;
        let mut definition = Definition::resolve(self, &ddl.target.name, arguments)?;
        let implementation = self.operator_implementation(ddl, &mut definition)?;
        let owner = self.types.creation.bind_owner()?;
        let catalog = self.catalog.catalog_read_view();
        let mut changes = OperatorChanges::new(self.publication);
        let mut row = if let Some(previous) = definition.existing(&catalog)? {
            self.require_operator_owner(previous.owner, previous.symbol.as_str())?;
            previous
        } else {
            definition.shell(self, owner.identity(), &changes)?
        };
        row.implementation = Some(implementation);
        row.temporary = definition.temporary;
        row.links = OperatorLinks::default();
        if let Some(commutator) = &ddl.commutator {
            row.links.commutator = Some(self.link(
                &mut changes,
                &row,
                commutator,
                Link::Commutator,
                LinkMode::Define,
            )?);
        }
        if let Some(negator) = &ddl.negator {
            row.links.negator =
                Some(self.link(&mut changes, &row, negator, Link::Negator, LinkMode::Define)?);
        }
        changes.write(row)?;
        self.types.creation.retain_owner(&owner)?;
        changes.publish();
        Ok(())
    }

    pub(super) fn link(
        &self,
        changes: &mut OperatorChanges<'_>,
        current: &StoredOperator,
        name: &OperatorName,
        link: Link,
        mode: LinkMode,
    ) -> Result<NonZeroU32, SQLError> {
        let arguments = match link {
            Link::Negator => current.arguments,
            Link::Commutator => current
                .arguments
                .reversed()
                .ok_or_else(|| error("42P13", "only binary operators can have commutators"))?,
        };
        let catalog = self.catalog.catalog_read_view();
        let existing = self.catalog.lookup_operator(&catalog, name, arguments)?;
        if mode == LinkMode::Alter {
            let Some(other) = existing.as_ref() else {
                return Err(self.missing_operator(name, arguments)?);
            };
            if let Some(id) = match link {
                Link::Commutator => current.links.commutator,
                Link::Negator => current.links.negator,
            } {
                if id.get() == other.oid {
                    return Ok(id);
                }
                return Err(super::alteration::cannot_change(link.name()));
            }
        }
        let mut peer = if let Some(found) = existing {
            if found.oid == current.oid.get() {
                return Ok(current.oid);
            }
            self.require_operator_owner(found.owner, found.name)?;
            let occupied = match link {
                Link::Commutator => found.commutator,
                Link::Negator => found.negator,
            };
            if occupied != 0 && occupied != current.oid.get() {
                let previous = catalog
                    .operator_by_oid(occupied)
                    .ok_or_else(|| error("42704", "linked operator does not exist"))?;
                let kind = link.name();
                return Err(error(
                    "42P13",
                    format!(
                        "{kind} operator {} is already the {kind} of operator {}",
                        found.name, previous.name
                    ),
                ));
            }
            changes
                .next
                .get(&found.oid)
                .copied()
                .ok_or_else(|| error("42501", "cannot change a system operator"))?
        } else {
            let definition = Definition::resolve(self, name, arguments)?;
            if current.namespace == definition.namespace
                && current.symbol == definition.symbol
                && current.arguments == arguments
            {
                return Ok(current.oid);
            }
            let pending = changes
                .next
                .iter()
                .find(|(_, entry)| {
                    entry.namespace == definition.namespace
                        && entry.symbol == definition.symbol
                        && entry.arguments == arguments
                })
                .map(|(_, entry)| *entry);
            match pending {
                Some(row) => row,
                None => definition.shell(self, current.owner, changes)?,
            }
        };
        *link.value(&mut peer.links) = Some(current.oid);
        changes.write(peer)?;
        Ok(peer.oid)
    }
}
