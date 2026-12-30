//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Operator lookup, including the bootstrap namespace and unfinished references.

mod alteration;
pub(crate) use alteration::reassign;
mod changes;
mod creation;
pub mod persistence;
mod search;
mod visibility;
pub(crate) use changes::remove;
pub(crate) use visibility::{operator_is_visible, OperatorRows, Selection};

use super::{
    context::CatalogContext,
    projection,
    type_support::{self, error, TypeSupportContext},
    CatalogReadView,
};
use std::num::NonZeroU32;
use uqa_sql::{
    ast::{OperatorName, OperatorTarget, WrittenType},
    catalog::{
        operators::{
            declared::{
                OperatorArguments, OperatorImplementation, OperatorLinks, OperatorSymbol,
                StoredOperator,
            },
            OperatorRow, OPERATORS,
        },
        temporary_namespace::is_temporary_schema_name,
        VirtualRelation,
    },
    SQLError,
};

impl CatalogReadView {
    pub(crate) fn operator_rows(&self) -> impl Iterator<Item = OperatorRow<'_>> {
        self.operator_catalog().rows()
    }

    pub(crate) fn operator_by_oid(&self, oid: u32) -> Option<OperatorRow<'_>> {
        self.operator_catalog().get(oid)
    }

    fn operator_signature(
        &self,
        namespace: i64,
        name: &str,
        arguments: OperatorArguments,
    ) -> Option<OperatorRow<'_>> {
        self.operator_catalog().signature(
            namespace,
            name,
            [
                arguments.left.map_or(0, NonZeroU32::get),
                arguments.right.get(),
            ],
        )
    }
}

impl CatalogContext<'_> {
    pub(crate) fn lookup_operator<'s>(
        &self,
        view: &'s CatalogReadView,
        name: &OperatorName,
        arguments: OperatorArguments,
    ) -> Result<Option<OperatorRow<'s>>, SQLError> {
        let lookup = |schema: &str| {
            view.operator_signature(
                projection::schema_object_oid(view, schema),
                &name.symbol,
                arguments,
            )
        };
        if let Some(schema) = &name.schema {
            self.require_namespace_usage_with_control(
                schema,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )?;
            return Ok(lookup(schema));
        }
        Ok(self
            .current_schema_names(true)?
            .iter()
            .filter(|schema| !is_temporary_schema_name(schema))
            .find_map(|schema| lookup(schema)))
    }
}

impl TypeSupportContext<'_> {
    pub(super) fn operator_type(
        &self,
        ty: &WrittenType,
        creation: bool,
    ) -> Result<NonZeroU32, SQLError> {
        let object = crate::schema::types::lock_and_resolve(&self.types, &ty.type_name)?;
        if creation {
            object.require_defined(&ty.type_name)?;
            super::security::type_inquiry::require_type_oid_usage(&self.catalog, object.oid())?;
        }
        NonZeroU32::new(object.oid())
            .ok_or_else(|| SQLError::Internal("invalid operator type OID".into()))
    }

    pub(super) fn arguments(
        &self,
        target: &OperatorTarget,
        creation: bool,
    ) -> Result<OperatorArguments, SQLError> {
        let left = target
            .left
            .as_ref()
            .map(|ty| self.operator_type(ty, creation))
            .transpose()?;
        let Some(right) = target.right.as_ref() else {
            if !creation {
                return Err(error("42601", "postfix operators are not supported"));
            }
            return Err(error(
                "42P13",
                if left.is_some() {
                    "operator right argument type must be specified"
                } else {
                    "operator argument types must be specified"
                },
            ));
        };
        Ok(OperatorArguments {
            left,
            right: self.operator_type(right, creation)?,
        })
    }
}

impl TypeSupportContext<'_> {
    fn require_operator_owner(
        &self,
        owner: uqa_core::catalog_role::RoleIdentity,
        name: &str,
    ) -> Result<(), SQLError> {
        if !self
            .types
            .binding
            .authority
            .current_user_has_role_privileges(&owner)
        {
            return Err(error("42501", format!("must be owner of operator {name}")));
        }
        Ok(())
    }

    pub(super) fn selected_operator<'s>(
        &self,
        view: &'s CatalogReadView,
        name: &OperatorName,
        arguments: OperatorArguments,
    ) -> Result<OperatorRow<'s>, SQLError> {
        match self.catalog.lookup_operator(view, name, arguments)? {
            Some(row) => Ok(row),
            None => Err(self.missing_operator(name, arguments)?),
        }
    }

    fn missing_operator(
        &self,
        name: &OperatorName,
        arguments: OperatorArguments,
    ) -> Result<SQLError, SQLError> {
        let left = arguments
            .left
            .map(|oid| self.routine_types.format_type_oid(oid.get()))
            .transpose()?;
        let right = self.routine_types.format_type_oid(arguments.right.get())?;
        Ok(missing_signature(name, left.as_deref(), &right))
    }

    fn drop_target(
        &self,
        target: &OperatorTarget,
    ) -> Result<uqa_sql::catalog::dependencies::ObjectAddress, SQLError> {
        use uqa_sql::catalog::dependencies::{ObjectAddress, OPERATOR_CLASS};
        let arguments = self.arguments(target, false)?;
        let view = self.catalog.catalog_read_view();
        let row = self.selected_operator(&view, &target.name, arguments)?;
        let namespace = u32::try_from(row.namespace)
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or_else(|| SQLError::Internal("invalid operator namespace".into()))?;
        let schema = super::namespaces::schema_name(&view, namespace)?;
        super::namespaces::ownership::SchemaObjectOwnership {
            kind: "operator",
            name: row.name,
            schema: &schema,
            owner: row.owner,
        }
        .require_owner(
            &self.catalog,
            row.name,
            true,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )?;
        Ok(ObjectAddress::whole(OPERATOR_CLASS, row.oid))
    }

    pub fn drop_operator(&self, ddl: &uqa_sql::ast::DropOperator) -> Result<(), SQLError> {
        self.types.writer.prepare_writer()?;
        crate::schema::deletion::perform_deletion(
            &self.deletion.catalog_removal_context(),
            |_| {
                let mut addresses = Vec::new();
                for target in &ddl.operators {
                    match self.drop_target(target) {
                        Ok(address) => addresses.push(address),
                        Err(SQLError::Routine {
                            sqlstate,
                            mut message,
                        }) if ddl.if_exists
                            && matches!(sqlstate.as_str(), "42704" | "42883" | "3F000") =>
                        {
                            if sqlstate == "42883" {
                                message = format!(
                                    "operator {} does not exist",
                                    qualified_name(&target.name)
                                );
                            }
                            self.types
                                .notices
                                .notice(uqa_sql::SQLNotice::notice(format!("{message}, skipping")));
                        }
                        Err(error) => return Err(error),
                    }
                }
                Ok(addresses)
            },
            ddl.cascade,
        )
    }
}

fn qualified_name(name: &OperatorName) -> String {
    name.schema.as_deref().map_or_else(
        || name.symbol.clone(),
        |schema| format!("{schema}.{}", name.symbol),
    )
}

pub(super) fn missing_signature(name: &OperatorName, left: Option<&str>, right: &str) -> SQLError {
    let name = qualified_name(name);
    let operands = match left {
        Some(left) => format!("{left} {name} {right}"),
        None => format!("{name} {right}"),
    };
    error("42883", format!("operator does not exist: {operands}"))
}

pub(super) fn missing(target: &OperatorTarget) -> SQLError {
    let Some(right) = target.right.as_ref() else {
        return error("42601", "postfix operators are not supported");
    };
    missing_signature(
        &target.name,
        target.left.as_ref().map(|ty| ty.written.as_str()),
        &right.written,
    )
}

impl CatalogContext<'_> {
    pub(crate) fn display_operator(
        &self,
        view: &CatalogReadView,
        row: OperatorRow<'_>,
        namespace: &str,
    ) -> Result<String, SQLError> {
        if view.operator_visible(row, &self.current_schema_names(true)?) {
            return Ok(row.name.to_owned());
        }
        Ok(format!(
            "{}.{}",
            uqa_sql::expr::quote_ident(namespace),
            row.name
        ))
    }
}

pub(super) fn relocate_member(
    context: &CatalogContext<'_>,
    publication: &dyn type_support::TypeSupportPublication,
    oid: u32,
    source: &str,
    destination: &str,
) -> Result<bool, SQLError> {
    let catalog = context.catalog_read_view();
    let mut changes = changes::OperatorChanges::new(publication);
    let mut row = changes
        .next
        .get(&oid)
        .copied()
        .ok_or_else(|| SQLError::Internal(format!("missing operator with OID {oid}")))?;
    if i64::from(row.namespace.get()) != projection::schema_object_oid(&catalog, source) {
        return Ok(false);
    }
    let namespace = projection::schema_object_oid(&catalog, destination);
    if catalog
        .operator_signature(namespace, row.symbol.as_str(), row.arguments)
        .is_some()
    {
        return Err(error(
            "42723",
            format!(
                "operator {} already exists in schema \"{destination}\"",
                row.symbol.as_str()
            ),
        ));
    }
    row.namespace = u32::try_from(namespace)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| SQLError::Internal("invalid operator destination namespace".into()))?;
    changes.write(row)?;
    changes.publish();
    Ok(true)
}

impl CatalogReadView {
    pub(crate) fn operator_visible(&self, row: OperatorRow<'_>, path: &[String]) -> bool {
        self.operator_catalog()
            .visible(
                row,
                path,
                |schema| Some(projection::schema_object_oid(self, schema)),
                true,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )
            .expect("ordinary operator visibility cannot be cancelled")
    }
}
