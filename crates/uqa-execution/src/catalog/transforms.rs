//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Register and remove language transforms in the type's definition transaction.

use super::type_support::{self, error, TypeSupportContext, TypeSupportPublication};
pub mod persistence;

use crate::{
    catalog::{identity::reserve_new_catalog_oid, projection},
    schema::{deletion::perform_deletion, types::lock_and_resolve},
};
use uqa_sql::{
    ast::{CreateTransform, DropTransform, RelationPersistence},
    catalog::{
        dependencies::{ObjectAddress, TRANSFORM_CLASS},
        languages::{language_name, language_oid},
        transforms::{BoundTransform, TransformDirection, TransformKey, TransformRoutines},
    },
    SQLError, SQLNotice,
};

pub(super) fn missing_language(name: &str) -> SQLError {
    error("42704", format!("language \"{name}\" does not exist"))
}

pub(super) fn find_language(name: &str) -> Option<u32> {
    language_oid(name).filter(|&oid| language_name(oid) == Some(name))
}

impl TypeSupportContext<'_> {
    pub fn create_transform(&self, statement: &CreateTransform) -> Result<(), SQLError> {
        let target = &statement.target;
        let types = &self.types;
        types.writer.prepare_writer()?;
        let ty = lock_and_resolve(types, &target.data_type.type_name)?;
        ty.require_defined(&target.data_type.type_name)?;
        if let Some(kind) = if projection::builtin_type_is_pseudo(ty.oid()) {
            Some("pseudo-type")
        } else if ty.is_domain() {
            Some("domain")
        } else {
            None
        } {
            return Err(error(
                "42809",
                format!("data type {} is a {kind}", target.data_type.written),
            ));
        }
        ty.require_owner(&types.binding)?;
        crate::catalog::security::type_inquiry::require_type_oid_usage(&self.catalog, ty.oid())?;
        let language =
            find_language(&target.language).ok_or_else(|| missing_language(&target.language))?;
        let key = TransformKey::new(ty.oid(), language)
            .ok_or_else(|| SQLError::Internal("zero transform target identity".into()))?;
        let from = statement
            .from_sql
            .as_ref()
            .map(|function| {
                type_support::routine(
                    self,
                    function,
                    type_support::Usage::Transform,
                    |routine, catalog, _| {
                        crate::catalog::selection_work::inline(routine.validate_transform(
                            catalog,
                            TransformDirection::FromSQL,
                            key.type_oid,
                            &uqa_core::memory::ProductionControl::uncontrolled(),
                            &mut (),
                        ))
                    },
                )
            })
            .transpose()?;
        let to = statement
            .to_sql
            .as_ref()
            .map(|function| {
                type_support::routine(
                    self,
                    function,
                    type_support::Usage::Transform,
                    |routine, catalog, _| {
                        crate::catalog::selection_work::inline(routine.validate_transform(
                            catalog,
                            TransformDirection::ToSQL,
                            key.type_oid,
                            &uqa_core::memory::ProductionControl::uncontrolled(),
                            &mut (),
                        ))
                    },
                )
            })
            .transpose()?;
        let routines =
            TransformRoutines::from_oids(from.map_or(0, |r| r.oid), to.map_or(0, |r| r.oid))
                .ok_or_else(|| {
                    SQLError::Internal("transform declaration has no support function".into())
                })?;
        let temporary = ty.persistence(&types.binding)? == RelationPersistence::Temporary
            || from.is_some_and(|r| r.temporary)
            || to.is_some_and(|r| r.temporary);
        let definition = BoundTransform {
            key,
            routines,
            temporary,
        };
        let old = self.publication.transforms().get(&key).copied();
        // Reserving a new OID refreshes this transaction's catalog after a lock wait.
        // Take the publication snapshot afterwards so concurrent additions to other types survive.
        let oid = match old {
            Some(row) => row.oid.get(),
            None => {
                let oid = reserve_new_catalog_oid(
                    types.identities.locks,
                    TRANSFORM_CLASS,
                    "transform",
                    |oid| {
                        Ok(self
                            .publication
                            .transforms()
                            .values()
                            .any(|row| i64::from(row.oid.get()) == oid))
                    },
                )?;
                u32::try_from(oid)
                    .map_err(|_| SQLError::Internal("invalid transform OID".into()))?
            }
        };
        let mut next = self.publication.transforms();
        let row = next.define(
            definition,
            statement.replace,
            &self.routine_types.format_type_oid(ty.oid())?,
            &target.language,
            || Ok(oid),
        )?;
        if let Some(catalog) = self.publication.support_catalog() {
            if !row.temporary || old.is_some_and(|previous| !previous.temporary) {
                persistence::write(catalog, key, (!row.temporary).then_some(row))?;
            }
        }
        self.publication.publish_transforms(next);
        Ok(())
    }

    pub fn drop_transform(&self, statement: &DropTransform) -> Result<(), SQLError> {
        let target = &statement.target;
        self.types.writer.prepare_writer()?;
        let ty = match lock_and_resolve(&self.types, &target.data_type.type_name) {
            Ok(ty) => ty,
            Err(SQLError::Routine { sqlstate, message })
                if statement.if_exists && matches!(sqlstate.as_str(), "42704" | "3F000") =>
            {
                self.types
                    .notices
                    .notice(SQLNotice::notice(format!("{message}, skipping")));
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let language = find_language(&target.language);
        if language.is_none() && !statement.if_exists {
            return Err(missing_language(&target.language));
        }
        let key = language.and_then(|lang| TransformKey::new(ty.oid(), lang));
        let registry = self.publication.transforms();
        let Some(row) = key.and_then(|key| registry.get(&key)) else {
            if statement.if_exists {
                self.types.notices.notice(SQLNotice::notice(format!(
                    "transform for type {} language \"{}\" does not exist, skipping",
                    target.data_type.written, target.language,
                )));
                return Ok(());
            }
            return Err(error(
                "42704",
                format!(
                    "transform for type {} language \"{}\" does not exist",
                    self.routine_types.format_type_oid(ty.oid())?,
                    target.language
                ),
            ));
        };
        ty.require_owner(&self.types.binding)?;
        let address = ObjectAddress::whole(TRANSFORM_CLASS, row.oid.get());
        perform_deletion(
            &self.deletion.catalog_removal_context(),
            |_| Ok(vec![address]),
            statement.cascade,
        )
    }
}

pub(crate) fn remove(
    publication: &dyn TypeSupportPublication,
    key: TransformKey,
) -> Result<(), SQLError> {
    let mut next = publication.transforms();
    let Some(row) = next.get(&key).copied() else {
        return Ok(());
    };
    next.remove(&key)?;
    if !row.temporary {
        if let Some(catalog) = publication.support_catalog() {
            persistence::write(catalog, key, None)?;
        }
    }
    publication.publish_transforms(next);
    Ok(())
}
