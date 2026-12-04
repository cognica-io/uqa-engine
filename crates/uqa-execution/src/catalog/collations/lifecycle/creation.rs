//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{error, CollationContext};
use crate::{
    catalog::{identity::reserve_new_catalog_oid, projection::NamespacedObject},
    row_locks::RelationLockMode,
};
use uqa_core::{memory::ProductionControl, RelationIdentity};
use uqa_sql::{
    ast::CollationOption,
    catalog::{
        collations::{
            creation::{parse, CollationSource},
            registry::CollationRef,
            CollationDefinition, CollationLocale,
        },
        dependencies::COLLATION_CLASS,
    },
    SQLError, SQLNotice,
};

impl CollationContext<'_> {
    pub(super) fn create(
        &self,
        name: &[String],
        options: &[CollationOption],
        if_not_exists: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let (target, identity) = self.creation.named_object_target(name, control)?;
        match parse(options, control)? {
            CollationSource::Copy(source) => {
                let oid = self.lock_object(source, RelationLockMode::AccessShare, control)?;
                let definitions = self.publication.collation_definitions();
                let entry = definitions
                    .collation(oid)
                    .ok_or_else(|| NamespacedObject::Collation.missing(source, control))?;
                if matches!(entry.definition.locale, CollationLocale::DatabaseDefault) {
                    return Err(error("42P17", "collation \"default\" cannot be copied"));
                }
                self.create_row(
                    &target,
                    &identity,
                    CollationDefinition {
                        version: None,
                        ..entry.definition
                    },
                    if_not_exists,
                    control,
                )
            }
            CollationSource::Define(mut definition) => {
                definition.prepare(&mut |notice| self.notices.notice(notice), control)?;
                self.create_row(
                    &target,
                    &identity,
                    definition.as_borrowed(),
                    if_not_exists,
                    control,
                )
            }
        }
    }

    fn create_row(
        &self,
        target: &str,
        identity: &RelationIdentity,
        definition: CollationDefinition<&str>,
        if_not_exists: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let actual;
        let version = match definition.version {
            Some(explicit) => Some(explicit),
            None => {
                actual = definition.actual_version(control)?;
                actual.as_deref()
            }
        };
        let owner = self.creation.bind_owner()?;
        self.creation.retain_owner(&owner)?;
        self.lock_name(target)?;
        let definitions = self.publication.collation_definitions();
        if let Some(row) = definitions.collation_named(&identity.schema, &identity.name, control)? {
            let encoding = if row.definition.encoding == 6 && definition.encoding == 6 {
                " for encoding \"UTF8\""
            } else {
                ""
            };
            let message = format!("collation \"{}\"{encoding} already exists", identity.name);
            if if_not_exists {
                self.notices.notice(
                    SQLNotice::notice(format!("{message}, skipping")).with_sqlstate("42710"),
                );
                return Ok(());
            }
            return Err(error("42710", message));
        }
        let oid =
            reserve_new_catalog_oid(self.creation.locks, COLLATION_CLASS, "collation", |oid| {
                Ok(u32::try_from(oid).is_ok_and(|oid| {
                    self.publication
                        .collation_definitions()
                        .collation(oid)
                        .is_some()
                }))
            })?;
        definition.validate_locale(identity, &mut |notice| self.notices.notice(notice), control)?;
        self.publish_row(CollationRef {
            oid: u32::try_from(oid)
                .map_err(|_| SQLError::Internal("invalid collation OID".into()))?,
            schema: &identity.schema,
            name: &identity.name,
            owner: owner.identity(),
            definition: CollationDefinition {
                version,
                ..definition
            },
        })
    }

    pub(super) fn refresh_version(
        &self,
        row: CollationRef<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let actual = row.definition.actual_version(control)?;
        match (row.definition.version, actual.as_deref()) {
            (Some(old), Some(new)) if old != new => {
                self.notices.notice(SQLNotice::notice(format!(
                    "changing version from {old} to {new}"
                )));
                self.publish_row(CollationRef {
                    definition: CollationDefinition {
                        version: Some(new),
                        ..row.definition
                    },
                    ..row
                })
            }
            (None, None) | (Some(_), Some(_)) => {
                self.notices
                    .notice(SQLNotice::notice("version has not changed"));
                Ok(())
            }
            _ => Err(error("XX000", "invalid collation version change")),
        }
    }
}
