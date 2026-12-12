//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Statistics object admission, ownership and publication.

pub mod analyze;
pub mod persistence;
mod source;
pub(crate) use source::Source;

use crate::{
    catalog::{
        identity::reserve_new_catalog_oid, namespaces::ownership::SchemaObjectOwnership,
        notices::CatalogNotices, projection::NamespacedObject,
        security::table_inquiry::TablePrivilegeContext,
    },
    row_locks::{
        binding::{RelationLockCatalog, RelationLockSession},
        RelationLockMode,
    },
    schema::{
        deletion::{perform_deletion, CatalogRemovalInputs},
        namespaces::{relations::RelationCreationContext, SchemaStatementWriter},
    },
};
use uqa_core::{memory::ProductionControl, CancellationToken, RelationIdentity};
use uqa_sql::{
    ast::{AlterStatisticsAction, IndexKey, StatisticsSelection, StatisticsStmt},
    catalog::{
        dependencies::{ObjectAddress, STATISTIC_EXT_CLASS},
        named_definitions::StoredDefinition,
        roles::identity::RoleBinding,
        statistics::{StatisticsObject, StatisticsObjects, StatisticsSamples},
    },
    schema::{
        statistics::{self, BoundStatisticsKeys},
        SchemaBindingContext, SchemaExpressionCatalog,
    },
    semantics::conflict::InferenceBindingScope,
    SQLError, SQLNotice,
};
use uqa_storage::PersistentStorageSession;

pub trait StatisticsTransactions {
    fn execute_statistics(&self, statement: &StatisticsStmt) -> Result<(), SQLError>;
}

pub trait StatisticsPublication {
    fn statistics_objects(&self) -> StatisticsObjects;
    fn statistics_storage(&self) -> Option<PersistentStorageSession>;
    fn publish_statistics_objects(&self, definitions: StatisticsObjects);
}

pub struct StatisticsContext<'a> {
    pub authority: TablePrivilegeContext<'a>,
    pub creation: RelationCreationContext<'a>,
    pub schema: &'a dyn SchemaExpressionCatalog,
    pub bindings: &'a dyn InferenceBindingScope,
    pub locks: &'a dyn RelationLockSession,
    pub relations: &'a dyn RelationLockCatalog,
    pub writer: &'a dyn SchemaStatementWriter,
    pub publication: &'a dyn StatisticsPublication,
    pub deletion: &'a dyn CatalogRemovalInputs,
    pub notices: &'a dyn CatalogNotices,
    pub cancellation: &'a CancellationToken,
}

fn error(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}

impl StatisticsContext<'_> {
    pub fn execute(&self, statement: &StatisticsStmt) -> Result<(), SQLError> {
        let definitions = self.publication.statistics_objects();
        let control =
            ProductionControl::new(definitions.budget(), self.cancellation, self.cancellation);
        self.writer.prepare_writer()?;
        match statement {
            StatisticsStmt::Create { .. } => {
                let (owned, _lease) = statement.clone_with_control(&control)?.into_parts();
                let StatisticsStmt::Create {
                    name,
                    table,
                    keys,
                    kinds,
                    if_not_exists,
                } = owned
                else {
                    unreachable!()
                };
                self.create(&name, &table, keys, &kinds, if_not_exists, &control)
            }
            StatisticsStmt::Alter {
                name,
                action,
                if_exists,
            } => self.alter(name, action, *if_exists, &control),
            StatisticsStmt::Drop {
                names,
                if_exists,
                cascade,
            } => self.drop_objects(names, *if_exists, *cascade, &control),
        }
    }

    fn publish(
        &self,
        prior: Option<&RelationIdentity>,
        name: RelationIdentity,
        row: StatisticsObject,
    ) -> Result<(), SQLError> {
        let mut objects = self.publication.statistics_objects();
        self.stage(&mut objects, prior, name, row)?;
        self.publication.publish_statistics_objects(objects);
        Ok(())
    }

    fn stage(
        &self,
        objects: &mut StatisticsObjects,
        prior: Option<&RelationIdentity>,
        name: RelationIdentity,
        row: StatisticsObject,
    ) -> Result<(), SQLError> {
        if let Some(old) = prior.filter(|old| **old != name) {
            objects.remove(old)?;
        }
        let durable = !row.is_temporary(&name);
        objects.insert(name.clone(), row)?;
        if let Some(storage) = self.publication.statistics_storage().filter(|_| durable) {
            persistence::write(
                &storage,
                prior,
                Some((
                    &name,
                    objects.get(&name).expect("inserted statistics object"),
                )),
            )?;
        }
        Ok(())
    }

    fn create(
        &self,
        requested: &[String],
        table: &str,
        fields: Vec<IndexKey>,
        kinds: &StatisticsSelection,
        if_not_exists: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let (table, kind) = self.bind_source(table, control)?;
        let view = self.authority.catalog.catalog_read_view();
        let snapshot = view.snapshot();
        let relation = Source::at(&view, &table)
            .ok_or_else(|| SQLError::UnknownTable(table.qualified_name()))?;
        let columns = relation.columns()?;
        let scope = self.bindings.binding_scope()?;
        let context = SchemaBindingContext {
            catalog: self.schema,
            binding: &scope.context(),
        };
        let definitions = &snapshot.definitions;
        let automatic = if requested.is_empty() {
            Some(statistics::automatic_name(&table.name, &fields, |name| {
                Ok(!definitions
                    .statistics_objects
                    .contains_key(&RelationIdentity::new(&table.schema, name)))
            })?)
        } else {
            None
        };
        let bound = BoundStatisticsKeys::bind(&context, &table.qualified_name(), &columns, fields)?;
        let owner = self.creation.bind_owner()?;
        self.authority.ensure_relation_owner(&table, kind)?;
        self.creation.retain_owner(&owner)?;
        let (name, identity) = if let Some(local) = automatic {
            self.creation
                .named_object_target(&[table.schema.clone(), local], control)?
        } else {
            self.creation.named_object_target(requested, control)?
        };
        NamespacedObject::Statistics.lock_name(self.creation.locks, &name)?;
        let current = self.publication.statistics_objects();
        if current.contains_key(&identity) {
            let message = format!("statistics object \"{}\" already exists", identity.name);
            if if_not_exists {
                self.notices.notice(
                    SQLNotice::notice(format!("{message}, skipping")).with_sqlstate("42710"),
                );
                return Ok(());
            }
            return Err(error("42710", message));
        }
        let keys = bound.define(&columns, kinds)?;
        let oid = reserve_new_catalog_oid(
            self.creation.locks,
            STATISTIC_EXT_CLASS,
            "statistics object",
            |oid| {
                Ok(self
                    .publication
                    .statistics_objects()
                    .values()
                    .any(|row| i64::from(row.oid.get()) == oid))
            },
        )?;
        let oid = u32::try_from(oid)
            .ok()
            .and_then(std::num::NonZeroU32::new)
            .ok_or_else(|| SQLError::Internal("invalid statistics object OID".into()))?;
        self.publish(
            None,
            identity,
            StatisticsObject {
                oid,
                owner: owner.identity(),
                table_oid: relation.oid(),
                temporary: relation.temporary(),
                target: None,
                keys,
                samples: StatisticsSamples::default(),
            },
        )
    }
}

pub(crate) fn ownership<'a>(
    name: &'a RelationIdentity,
    object: &StatisticsObject,
) -> SchemaObjectOwnership<'a> {
    SchemaObjectOwnership {
        kind: "statistics object",
        schema: &name.schema,
        name: &name.name,
        owner: object.owner,
    }
}

impl StatisticsContext<'_> {
    fn lock_object(
        &self,
        name: &[String],
        if_exists: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Option<u32>, SQLError> {
        match NamespacedObject::Statistics.lock(
            &self.authority.catalog,
            self.creation.locks,
            name,
            RelationLockMode::AccessExclusive,
            control,
        ) {
            Ok(oid) => Ok(Some(oid)),
            Err(err) if if_exists && matches!(err.sqlstate(), Some("42704" | "3F000")) => {
                self.notices
                    .notice(SQLNotice::notice(format!("{err}, skipping")));
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    fn alter(
        &self,
        requested: &[String],
        action: &AlterStatisticsAction,
        if_exists: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let owner = match action {
            AlterStatisticsAction::OwnerTo(spec) => {
                Some(self.creation.bind_replacement_owner(spec)?)
            }
            _ => None,
        };
        let Some(oid) = self.lock_object(requested, if_exists, control)? else {
            return Ok(());
        };
        let objects = self.publication.statistics_objects();
        let (name, row) = objects
            .by_oid(oid)
            .ok_or_else(|| NamespacedObject::Statistics.missing(requested, control))?;
        let rights = ownership(name, row);
        let next = match action {
            AlterStatisticsAction::SetTarget(value) => {
                rights.require_owner(
                    &self.authority.catalog,
                    &requested.join("."),
                    false,
                    control,
                )?;
                let (target, notice) = statistics::target(*value)?;
                if let Some(notice) = notice {
                    self.notices.notice(notice);
                }
                let (mut updated, _lease) = row.copy_definition(control)?.into_parts();
                updated.target = target;
                return self.publish(Some(name), name.clone(), updated);
            }
            AlterStatisticsAction::RenameTo(local) => {
                rights.require_owner(&self.authority.catalog, &name.name, false, control)?;
                self.creation.ensure_namespace_create(&name.schema)?;
                RelationIdentity::new(&name.schema, local)
            }
            AlterStatisticsAction::SetSchema(schema) => {
                let destination = self
                    .creation
                    .relocation_target(&RelationIdentity::new(schema, &name.name))?;
                if destination.schema == name.schema {
                    return Ok(());
                }
                uqa_sql::schema::namespaces::check_set_namespace(
                    &name.schema,
                    &destination.schema,
                    false,
                    &self.creation.state.temporary_schema_name(),
                )?;
                rights.require_owner(&self.authority.catalog, &name.name, false, control)?;
                destination
            }
            AlterStatisticsAction::OwnerTo(_) => {
                return self.change_owner(
                    name,
                    row,
                    owner.as_ref().expect("bound OWNER TO role"),
                    control,
                );
            }
        };
        NamespacedObject::Statistics.lock_name(self.creation.locks, &next.qualified_name())?;
        if self.publication.statistics_objects().contains_key(&next) {
            return Err(error(
                "42710",
                format!(
                    "statistics object \"{}\" already exists in schema \"{}\"",
                    next.name, next.schema
                ),
            ));
        }
        let (updated, _lease) = row.copy_definition(control)?.into_parts();
        self.publish(Some(name), next, updated)
    }

    fn change_owner(
        &self,
        name: &RelationIdentity,
        row: &StatisticsObject,
        owner: &RoleBinding,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if row.owner == owner.identity() {
            return Ok(());
        }
        ownership(name, row).require_transfer(
            &self.authority.catalog,
            &self.creation,
            owner,
            control,
        )?;
        let (mut updated, _lease) = row.copy_definition(control)?.into_parts();
        updated.owner = owner.identity();
        self.publish(Some(name), name.clone(), updated)
    }

    fn drop_objects(
        &self,
        names: &[Vec<String>],
        if_exists: bool,
        cascade: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let mut originals = Vec::with_capacity(names.len());
        for requested in names {
            let Some(oid) = self.lock_object(requested, if_exists, control)? else {
                continue;
            };
            let objects = self.publication.statistics_objects();
            let (name, row) = objects
                .by_oid(oid)
                .ok_or_else(|| NamespacedObject::Statistics.missing(requested, control))?;
            ownership(name, row).require_owner(
                &self.authority.catalog,
                &requested.join("."),
                true,
                control,
            )?;
            originals.push(ObjectAddress::whole(STATISTIC_EXT_CLASS, oid));
        }
        perform_deletion(
            &self.deletion.catalog_removal_context(),
            |_| Ok(originals.clone()),
            cascade,
        )
    }
}

pub(crate) fn remove(publication: &dyn StatisticsPublication, oid: u32) -> Result<(), SQLError> {
    let mut objects = publication.statistics_objects();
    let Some((identity, row)) = objects.by_oid(oid) else {
        return Ok(());
    };
    let name = identity.clone();
    let durable = !row.is_temporary(&name);
    objects.remove(&name)?;
    if let Some(storage) = publication.statistics_storage().filter(|_| durable) {
        persistence::write(&storage, Some(&name), None)?;
    }
    publication.publish_statistics_objects(objects);
    Ok(())
}

impl StatisticsContext<'_> {
    pub(crate) fn reassign_owner(&self, oid: u32, recipient: &RoleBinding) -> Result<(), SQLError> {
        let objects = self.publication.statistics_objects();
        let (name, row) = objects.by_oid(oid).ok_or_else(|| {
            error(
                "42704",
                "statistics object disappeared during owner transfer",
            )
        })?;
        let control =
            ProductionControl::new(objects.budget(), self.cancellation, self.cancellation);
        self.change_owner(name, row, recipient, &control)
    }

    pub(crate) fn relocate_schema(&self, old: &str, new: &str) -> Result<(), SQLError> {
        let original = self.publication.statistics_objects();
        let control =
            ProductionControl::new(original.budget(), self.cancellation, self.cancellation);
        for (name, object) in original.iter() {
            self.cancellation.check()?;
            if name.schema != old {
                continue;
            }
            let oid = object.oid.get();
            let lock = NamespacedObject::Statistics.lock_oid(
                self.creation.locks,
                oid,
                RelationLockMode::AccessExclusive,
            )?;
            let current = self.publication.statistics_objects();
            if let Some((identity, row)) =
                current.by_oid(oid).filter(|(name, _)| name.schema == old)
            {
                lock.retain();
                let (owned, _lease) = row.copy_definition(&control)?.into_parts();
                self.publish(
                    Some(identity),
                    RelationIdentity::new(new, &identity.name),
                    owned,
                )?;
            }
        }
        Ok(())
    }
}

impl StatisticsContext<'_> {
    pub fn rename_column(&self, oid: u32, from: &str, to: &str) -> Result<(), SQLError> {
        self.rewrite_keys(oid, |expr| {
            uqa_sql::schema::dependencies::rewrites::rename_schema_expr_column(expr, from, to)
        })
    }

    pub fn rename_relation(
        &self,
        oid: u32,
        from: &RelationIdentity,
        to: &str,
    ) -> Result<(), SQLError> {
        self.rewrite_keys(oid, |expr| {
            uqa_sql::schema::dependencies::rewrites::rename_schema_expr_relation(expr, from, to)
        })
    }

    /// Name-based expression leaves follow the locked table. Bare keys already
    /// carry the stable attribute numbers and require no rewrite.
    fn rewrite_keys(
        &self,
        oid: u32,
        rewrite: impl Fn(&mut uqa_sql::ast::Expr) -> Result<(), String>,
    ) -> Result<(), SQLError> {
        let original = self.publication.statistics_objects();
        let control =
            ProductionControl::new(original.budget(), self.cancellation, self.cancellation);
        for object in original.values() {
            self.cancellation.check()?;
            if object.table_oid != oid || object.keys.expressions.is_empty() {
                continue;
            }
            let id = object.oid.get();
            let lock = NamespacedObject::Statistics.lock_oid(
                self.creation.locks,
                id,
                RelationLockMode::AccessExclusive,
            )?;
            let current = self.publication.statistics_objects();
            if let Some((name, row)) = current.by_oid(id).filter(|(_, row)| row.table_oid == oid) {
                let (mut next, _lease) = row.copy_definition(&control)?.into_parts();
                for expr in &mut next.keys.expressions {
                    rewrite(expr).map_err(SQLError::Internal)?;
                }
                if next.keys.expressions != row.keys.expressions {
                    lock.retain();
                    self.publish(Some(name), name.clone(), next)?;
                }
            }
        }
        Ok(())
    }
}
