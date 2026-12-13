//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve membership while the selected objects are locked, retaining member OIDs for unchanged associations.

use super::{diagnostic, error, PublicationContext};
use crate::{
    catalog::{projection, CatalogReadView, CatalogTableSnapshot},
    row_locks::{binding::lock_descendants, shared_objects::SharedCatalogLock, RelationLockMode},
};
use std::num::NonZeroU32;
use uqa_core::{memory::ProductionControl, RelationIdentity};
use uqa_sql::{
    ast::{Expr, PublicationChange, PublicationMember, RelationPersistence},
    catalog::{
        dependencies::NAMESPACE_CLASS,
        publications::{PublishedSchema, PublishedTable, StoredPublication},
        resolution::RelationKind,
        security::ownership::require_relation_ownership,
        temporary_namespace::{is_temporary_schema_name, TOAST_SCHEMA},
        PG_CATALOG_SCHEMA,
    },
    schema::{
        constraint_metadata::CatalogOidClass,
        publications::{bind_filter, publication_columns},
        SchemaBindingContext,
    },
    SQLError,
};

struct Table {
    identity: RelationIdentity,
    relation: NonZeroU32,
    columns: Vec<i16>,
    filter: Option<Expr>,
}

#[derive(Default)]
struct Targets {
    tables: Vec<Table>,
    schemas: Vec<(String, NonZeroU32)>,
}

pub(in crate::catalog) fn schema_oid(
    view: &CatalogReadView,
    schema: &str,
) -> Result<NonZeroU32, SQLError> {
    u32::try_from(projection::schema_object_oid(view, schema))
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| SQLError::Internal("invalid schema OID".into()))
}

fn invalid_relation(name: &str, detail: &str) -> SQLError {
    diagnostic(
        "22023",
        format!("cannot add relation \"{name}\" to publication"),
        detail,
    )
}

fn invalid_list(name: &str, table: &RelationIdentity, detail: &str) -> SQLError {
    diagnostic(
        "22023",
        format!(
            "cannot use column list for relation \"{}\" in publication \"{name}\"",
            table.qualified_name()
        ),
        detail,
    )
}

impl PublicationContext<'_> {
    fn resolve_schema(&self, requested: Option<String>) -> Result<(String, NonZeroU32), SQLError> {
        let name = match requested {
            Some(name) => name,
            None => self
                .catalog
                .current_schema_name()?
                .ok_or_else(|| error("3F000", "no schema has been selected to create in"))?,
        };
        if name == PG_CATALOG_SCHEMA || name == TOAST_SCHEMA || is_temporary_schema_name(&name) {
            return Err(diagnostic(
                "22023",
                format!("cannot add schema \"{name}\" to publication"),
                "This operation is not supported for system schemas.",
            ));
        }
        let missing = || error("3F000", format!("schema \"{name}\" does not exist"));
        let view = self.catalog.catalog_read_view();
        if !view.has_schema(&name) {
            return Err(missing());
        }
        let oid = schema_oid(&view, &name)?;
        let lock = self.roles.session.acquire_shared_catalog(
            SharedCatalogLock::Object {
                class_id: NAMESPACE_CLASS,
                oid: oid.get(),
            },
            RelationLockMode::AccessShare,
        )?;
        self.roles.session.refresh_shared_catalog()?;
        let view = self.catalog.catalog_read_view();
        if !view.has_schema(&name) || schema_oid(&view, &name)? != oid {
            return Err(missing());
        }
        lock.retain();
        Ok((name, oid))
    }

    fn table_names(
        &self,
        requested: &str,
        only: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Vec<RelationIdentity>, SQLError> {
        let (table, _) = self.catalog.bind_ddl_source(
            self.locks,
            self.relations,
            requested,
            RelationLockMode::ShareUpdateExclusive,
            control,
            |identity, kind| {
                if kind != RelationKind::Table {
                    return Err(invalid_relation(
                        &identity.name,
                        self.catalog
                            .bound_relation_catalog_kind(identity, kind)?
                            .unsupported_detail(),
                    ));
                }
                if uqa_sql::catalog::SystemRelation::at(&identity.schema, &identity.name).is_some()
                {
                    return Err(invalid_relation(
                        &identity.name,
                        "This operation is not supported for system tables.",
                    ));
                }
                Ok(())
            },
        )?;
        let view = self.catalog.catalog_read_view();
        let root = view
            .snapshot()
            .tables
            .get(&table)
            .ok_or_else(|| SQLError::UnknownTable(requested.into()))?;
        if only || root.hierarchy.partition_spec.is_some() {
            return Ok(vec![table]);
        }
        let name = table.qualified_name();
        let names = self.relations.descendants(&name)?;
        lock_descendants(
            self.relations,
            self.locks,
            names.iter().filter(|n| **n != name).cloned(),
            RelationLockMode::ShareUpdateExclusive,
            false,
        )?;
        names
            .iter()
            .map(|n| RelationIdentity::from_legacy_name(n).map_err(SQLError::Internal))
            .collect()
    }

    fn resolve_table(
        &self,
        identity: RelationIdentity,
        table: &CatalogTableSnapshot,
        columns: &[String],
        filter: Option<&Expr>,
        dropping: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Table, SQLError> {
        if !dropping {
            require_relation_ownership(
                &identity.name,
                "table",
                self.authority
                    .current_user_has_role_identity_privileges(table.security.role_owner),
            )?;
        }
        match table.persistence {
            RelationPersistence::Permanent => {}
            RelationPersistence::Unlogged => {
                return Err(invalid_relation(
                    &identity.name,
                    "This operation is not supported for unlogged tables.",
                ))
            }
            RelationPersistence::Temporary => {
                return Err(invalid_relation(
                    &identity.name,
                    "This operation is not supported for temporary tables.",
                ))
            }
        }
        let relation = NonZeroU32::new(table.catalog_oids.relation)
            .ok_or_else(|| SQLError::Internal("invalid publication table OID".into()))?;
        if dropping {
            // DROP checks the association before rejecting the presence of a predicate.
            return Ok(Table {
                identity,
                relation,
                columns: Vec::new(),
                filter: filter.cloned(),
            });
        }
        let columns = publication_columns(&table.columns, &identity.name, columns)?;
        let filter = filter
            .map(|expr| {
                let scope = self.bindings.binding_scope()?;
                let context = SchemaBindingContext {
                    catalog: self.schema,
                    binding: &scope.context(),
                };
                bind_filter(
                    &context,
                    &identity.qualified_name(),
                    &table.columns,
                    expr.clone(),
                    control,
                )
            })
            .transpose()?;
        Ok(Table {
            identity,
            relation,
            columns,
            filter,
        })
    }

    fn resolve_members(
        &self,
        publication: &str,
        via_root: bool,
        members: Vec<PublicationMember>,
        dropping: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Targets, SQLError> {
        let mut targets = Targets::default();
        for member in members {
            control.check()?;
            match member {
                PublicationMember::Schema(name) => {
                    let entry = self.resolve_schema(name)?;
                    if !targets.schemas.contains(&entry) {
                        targets.schemas.push(entry);
                    }
                }
                PublicationMember::Table {
                    relation,
                    only,
                    columns,
                    filter,
                } => {
                    if dropping && !columns.is_empty() {
                        return Err(error(
                            "42601",
                            "column list must not be specified in ALTER PUBLICATION ... DROP",
                        ));
                    }
                    let names = self.table_names(&relation, only, control)?;
                    let view = self.catalog.catalog_read_view();
                    for identity in names {
                        control.check()?;
                        let table = view
                            .snapshot()
                            .tables
                            .get(&identity)
                            .ok_or_else(|| SQLError::UnknownTable(identity.qualified_name()))?;
                        if let Some(previous) =
                            targets.tables.iter().find(|v| v.identity == identity)
                        {
                            if previous.filter.is_some() || filter.is_some() {
                                return Err(error(
                                    "42710",
                                    format!(
                                        "conflicting or redundant WHERE clauses for table \"{}\"",
                                        identity.name
                                    ),
                                ));
                            }
                            if !previous.columns.is_empty() || !columns.is_empty() {
                                return Err(error(
                                    "42710",
                                    format!(
                                        "conflicting or redundant column lists for table \"{}\"",
                                        identity.name
                                    ),
                                ));
                            }
                            continue;
                        }
                        if !dropping && !via_root && table.hierarchy.partition_spec.is_some() {
                            if filter.is_some() {
                                let name = &identity.name;
                                return Err(diagnostic(
                                    "22023",
                                    format!("cannot use publication WHERE clause for relation \"{name}\""),
                                    "WHERE clause cannot be used for a partitioned table when publish_via_partition_root is false.",
                                ));
                            }
                            if !columns.is_empty() {
                                return Err(invalid_list(
                                    publication,
                                    &identity,
                                    "Column lists cannot be specified for partitioned tables when publish_via_partition_root is false.",
                                ));
                            }
                        }
                        targets.tables.push(self.resolve_table(
                            identity,
                            table,
                            &columns,
                            filter.as_deref(),
                            dropping,
                            control,
                        )?);
                    }
                }
            }
        }
        Ok(targets)
    }

    pub(super) fn edit_members(
        &self,
        name: &str,
        row: &mut StoredPublication,
        action: PublicationChange,
        members: Vec<PublicationMember>,
        creating: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let has_schemas = members
            .iter()
            .any(|m| matches!(m, PublicationMember::Schema(_)));
        if row.all_tables && !creating {
            let kind = if has_schemas { "Schemas" } else { "Tables" };
            return Err(diagnostic(
                "55000",
                format!("publication \"{name}\" is defined as FOR ALL TABLES"),
                format!("{kind} cannot be added to or dropped from FOR ALL TABLES publications."),
            ));
        }
        if has_schemas
            && action != PublicationChange::Drop
            && !self.authority.current_user_is_superuser()
        {
            return Err(error(
                "42501",
                if creating {
                    "must be superuser to create FOR TABLES IN SCHEMA publication"
                } else {
                    "must be superuser to add or set schemas"
                },
            ));
        }
        let targets = self.resolve_members(
            name,
            row.via_root,
            members,
            action == PublicationChange::Drop,
            control,
        )?;
        if action == PublicationChange::Set {
            row.tables.retain(|r| {
                targets.tables.iter().any(|t| {
                    t.relation == r.relation && t.columns == r.columns && t.filter == r.filter
                })
            });
            row.schemas
                .retain(|r| targets.schemas.iter().any(|s| s.1 == r.namespace));
        }
        if has_schemas
            && action == PublicationChange::Add
            && row.tables.iter().any(|r| !r.columns.is_empty())
        {
            return Err(diagnostic(
                "22023",
                format!("cannot add schema to publication \"{name}\""),
                "Schemas cannot be added if any tables that specify a column list are already part of the publication.",
            ));
        }
        for (schema, namespace) in targets.schemas {
            control.check()?;
            let position = row
                .schemas
                .binary_search_by_key(&namespace, |r| r.namespace);
            match (position, action) {
                (Ok(i), PublicationChange::Drop) => {
                    row.schemas.remove(i);
                }
                (Ok(_), PublicationChange::Add) => {
                    return Err(error(
                        "42710",
                        format!("schema \"{schema}\" is already member of publication \"{name}\""),
                    ))
                }
                (Ok(_), PublicationChange::Set) => {}
                (Err(_), PublicationChange::Drop) => {
                    return Err(error(
                        "42704",
                        format!("tables from schema \"{schema}\" are not part of the publication"),
                    ))
                }
                (Err(i), _) => row.schemas.insert(
                    i,
                    PublishedSchema {
                        oid: self.allocate(CatalogOidClass::PublicationNamespace)?,
                        namespace,
                    },
                ),
            }
        }
        for target in targets.tables {
            control.check()?;
            self.apply_table(name, row, action, target)?;
        }
        Ok(())
    }

    fn apply_table(
        &self,
        name: &str,
        row: &mut StoredPublication,
        action: PublicationChange,
        target: Table,
    ) -> Result<(), SQLError> {
        let Table {
            identity,
            relation,
            columns,
            filter,
        } = target;
        let table = &identity.name;
        let index = match (
            row.tables.binary_search_by_key(&relation, |t| t.relation),
            action,
        ) {
            (Ok(i), PublicationChange::Drop) => {
                if filter.is_some() {
                    return Err(error(
                        "42601",
                        "cannot use a WHERE clause when removing a table from a publication",
                    ));
                }
                row.tables.remove(i);
                return Ok(());
            }
            (Ok(_), PublicationChange::Add) => {
                return Err(error(
                    "42710",
                    format!("relation \"{table}\" is already member of publication \"{name}\""),
                ))
            }
            (Ok(_), PublicationChange::Set) => return Ok(()),
            (Err(_), PublicationChange::Drop) => {
                return Err(error(
                    "42704",
                    format!("relation \"{table}\" is not part of the publication"),
                ))
            }
            (Err(i), _) => i,
        };
        if !columns.is_empty() && !row.schemas.is_empty() {
            return Err(invalid_list(
                name,
                &identity,
                "Column lists cannot be specified in publications containing FOR TABLES IN SCHEMA elements.",
            ));
        }
        row.tables.insert(
            index,
            PublishedTable {
                oid: self.allocate(CatalogOidClass::PublicationRelation)?,
                relation,
                columns,
                filter,
            },
        );
        Ok(())
    }
}
