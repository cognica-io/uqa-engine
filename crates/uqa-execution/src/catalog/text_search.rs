//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Text search configuration definition transactions.

mod mappings;
pub mod persistence;

use crate::{
    catalog::{
        context::CatalogContext,
        identity::reserve_new_catalog_oid,
        notices::CatalogNotices,
        projection::{self, NamespacedObject},
        security::roles::locking::RoleLockContext,
    },
    row_locks::{shared_objects::SharedCatalogLock, RelationLockMode},
    schema::{
        deletion::{perform_deletion, CatalogRemovalInputs},
        namespaces::{relations::RelationCreationContext, SchemaStatementWriter},
    },
};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    CancellationToken, RelationIdentity,
};
use uqa_sql::{
    ast::{RelationPersistence, TextSearchConfigurationOption, TextSearchConfigurationStmt},
    catalog::{
        dependencies::{ObjectAddress, TEXT_SEARCH_CONFIG_CLASS},
        roles::memberships::role_inherits_with_control,
        text_search::{
            configurations::{
                Configuration, ConfigurationChange, ConfigurationRef, Configurations,
            },
            CONFIGURATIONS, DEFAULT_PARSER_OID,
        },
    },
    SQLError, SQLNotice,
};
use uqa_storage::CatalogFacade;

pub trait ConfigurationPublication {
    fn configurations(&self) -> Configurations;
    fn configuration_catalog(&self) -> Option<&dyn CatalogFacade>;
    fn publish_configurations(&self, next: Configurations);
}

pub struct ConfigurationContext<'a> {
    pub catalog: CatalogContext<'a>,
    pub creation: RelationCreationContext<'a>,
    pub writer: &'a dyn SchemaStatementWriter,
    pub publication: &'a dyn ConfigurationPublication,
    pub deletion: &'a dyn CatalogRemovalInputs,
    pub notices: &'a dyn CatalogNotices,
    pub cancellation: &'a CancellationToken,
}

pub trait ConfigurationTransactions {
    fn execute_configuration(&self, stmt: &TextSearchConfigurationStmt) -> Result<(), SQLError>;
}

fn error(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}

fn duplicate(index: &str, detail: String) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "23505".into(),
        message: format!("duplicate key value violates unique constraint \"{index}\""),
        detail: Some(detail),
        hint: None,
    }
}

impl ConfigurationContext<'_> {
    pub fn execute(&self, stmt: &TextSearchConfigurationStmt) -> Result<(), SQLError> {
        let budget = self.publication.configurations().budget().clone();
        let control = ProductionControl::new(&budget, self.cancellation, self.cancellation);
        self.writer.prepare_writer()?;
        match stmt {
            TextSearchConfigurationStmt::Create { name, options } => {
                self.create(name, options, &control)
            }
            TextSearchConfigurationStmt::Map {
                name,
                tokens,
                change,
            } => self.change_mappings(name, tokens, change, &control),
            TextSearchConfigurationStmt::Drop {
                names,
                if_exists,
                cascade,
            } => self.drop_configurations(names, *if_exists, *cascade, &control),
        }
    }

    fn lock_configuration(
        &self,
        name: &[String],
        mode: RelationLockMode,
        control: &ProductionControl<'_>,
    ) -> Result<u32, SQLError> {
        let resolve = || {
            let oid =
                NamespacedObject::Configuration.require(&self.catalog, name, false, control)?;
            u32::try_from(oid)
                .map_err(|_| SQLError::Internal("invalid text search configuration OID".into()))
        };
        loop {
            let oid = resolve()?;
            let guard = self.creation.locks.acquire_shared_catalog(
                SharedCatalogLock::Object {
                    class_id: TEXT_SEARCH_CONFIG_CLASS,
                    oid,
                },
                mode,
            )?;
            self.creation.locks.refresh_shared_catalog()?;
            if resolve()? == oid {
                guard.retain();
                return Ok(oid);
            }
        }
    }

    fn require_owner(
        &self,
        config: ConfigurationRef<'_>,
        name: &[String],
        schema_owner_may_drop: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let catalog = self.catalog.catalog_read_view();
        let definitions = &catalog.snapshot().definitions;
        let current = self.catalog.current_role();
        let owns = |owner| {
            role_inherits_with_control(
                &definitions.roles,
                &definitions.role_memberships,
                &current,
                &owner,
                control,
            )
        };
        if owns(config.owner)? {
            return Ok(());
        }
        if schema_owner_may_drop {
            if let Some(schema) = self.catalog.schema_security_for_privilege(config.schema) {
                if owns(schema.role_owner)? {
                    return Ok(());
                }
            }
        }
        Err(error(
            "42501",
            format!(
                "must be owner of text search configuration {}",
                name.join(".")
            ),
        ))
    }

    fn sources(
        &self,
        options: &[TextSearchConfigurationOption],
        control: &ProductionControl<'_>,
    ) -> Result<Option<u32>, SQLError> {
        let mut copy = None;
        let mut parser = false;
        for option in options {
            let kind = match option.name.as_str() {
                "parser" => NamespacedObject::Parser,
                "copy" => NamespacedObject::Configuration,
                other => {
                    return Err(error(
                        "42601",
                        format!("text search configuration parameter \"{other}\" not recognized"),
                    ))
                }
            };
            let name = option.value.as_ref().ok_or_else(|| {
                error(
                    "42601",
                    format!("argument of {} must be a name", option.name),
                )
            })?;
            match kind {
                NamespacedObject::Configuration => {
                    copy = Some(self.lock_configuration(
                        name,
                        RelationLockMode::AccessShare,
                        control,
                    )?);
                }
                _ => {
                    kind.require(&self.catalog, name, false, control)?;
                    parser = true;
                }
            }
        }
        match (parser, copy) {
            (true, Some(_)) => Err(error(
                "42601",
                "cannot specify both PARSER and COPY options",
            )),
            (false, None) => Err(error("42P17", "text search parser is required")),
            _ => Ok(copy),
        }
    }

    fn create(
        &self,
        name: &[String],
        options: &[TextSearchConfigurationOption],
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let (schema, local) = projection::split_object_name(name, control)?;
        let requested = schema.map_or_else(
            || uqa_sql::expr::quote_ident(local),
            |schema| RelationIdentity::new(schema, local).qualified_name(),
        );
        let (target, _) = self
            .creation
            .relation_target(&requested, RelationPersistence::Permanent)?;
        let identity = RelationIdentity::from_legacy_name(&target).map_err(SQLError::Internal)?;
        let source = self.sources(options, control)?;
        let roles = RoleLockContext {
            roles: self.creation.roles,
            session: self.creation.locks,
        };
        let owner = roles.bind(&self.catalog.current_role())?;
        roles.lock(&owner, RelationLockMode::AccessShare)?;
        let guard = self.creation.locks.acquire_shared_catalog(
            SharedCatalogLock::Name {
                class_id: TEXT_SEARCH_CONFIG_CLASS,
                name: &target,
            },
            RelationLockMode::AccessExclusive,
        )?;
        self.creation.locks.refresh_shared_catalog()?;
        let existing = self.publication.configurations();
        if existing
            .configurations()
            .any(|cfg| cfg.name == identity.name && cfg.schema == identity.schema)
        {
            let namespace =
                projection::schema_object_oid(&self.catalog.catalog_read_view(), &identity.schema);
            return Err(duplicate(
                "pg_ts_config_cfgname_index",
                format!(
                    "Key (cfgname, cfgnamespace)=({}, {namespace}) already exists.",
                    identity.name
                ),
            ));
        }
        guard.retain();
        let mut mappings = ProductionVec::new(*control);
        if let Some(oid) = source {
            for (token, _, dict) in existing
                .configuration(oid)
                .ok_or_else(|| error("42704", "text search configuration disappeared"))?
                .mappings()
            {
                control.check()?;
                mappings.push_copy((token, dict))?;
            }
        }
        let oid = reserve_new_catalog_oid(
            self.creation.locks,
            TEXT_SEARCH_CONFIG_CLASS,
            "text search configuration",
            |oid| {
                Ok(u32::try_from(oid).is_ok_and(|id| {
                    self.publication
                        .configurations()
                        .configuration(id)
                        .is_some()
                }))
            },
        )?;
        let oid = u32::try_from(oid)
            .map_err(|_| SQLError::Internal("invalid text search configuration OID".into()))?;
        self.define(
            oid,
            identity,
            owner.identity(),
            DEFAULT_PARSER_OID,
            mappings.finish()?,
        )
    }

    fn define(
        &self,
        oid: u32,
        identity: RelationIdentity,
        owner: uqa_core::catalog_role::RoleIdentity,
        parser: u32,
        mappings: Produced<Vec<(i32, u32)>>,
    ) -> Result<(), SQLError> {
        let (mappings, _retained) = mappings.into_parts();
        let cfg = Configuration {
            identity,
            owner,
            parser,
            mappings,
        };
        let temporary =
            uqa_sql::catalog::temporary_namespace::is_temporary_schema_name(&cfg.identity.schema);
        let mut next = self.publication.configurations();
        next.insert(oid, ConfigurationChange::Defined(cfg))?;
        if let Some(catalog) = self
            .publication
            .configuration_catalog()
            .filter(|_| !temporary)
        {
            persistence::write(catalog, oid, next.get(&oid))?;
        }
        self.publication.publish_configurations(next);
        Ok(())
    }

    fn drop_configurations(
        &self,
        names: &[Vec<String>],
        if_exists: bool,
        cascade: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let mut originals = Vec::with_capacity(names.len());
        for name in names {
            let oid =
                match self.lock_configuration(name, RelationLockMode::AccessExclusive, control) {
                    Ok(oid) => oid,
                    Err(err) if if_exists && matches!(err.sqlstate(), Some("42704" | "3F000")) => {
                        self.notices
                            .notice(SQLNotice::notice(format!("{err}, skipping")));
                        continue;
                    }
                    Err(err) => return Err(err),
                };
            let registry = self.publication.configurations();
            let config = registry
                .configuration(oid)
                .ok_or_else(|| NamespacedObject::Configuration.missing(name, control))?;
            self.require_owner(config, name, true, control)?;
            if oid == uqa_sql::catalog::text_search::SIMPLE_CONFIGURATION_OID {
                let name = uqa_sql::expr::quote_ident(config.name);
                return Err(error(
                    "2BP01",
                    format!("cannot drop text search configuration {name} because it is required by the database system"),
                ));
            }
            originals.push(ObjectAddress::whole(TEXT_SEARCH_CONFIG_CLASS, oid));
        }
        perform_deletion(
            &self.deletion.catalog_removal_context(),
            |_| Ok(originals.clone()),
            cascade,
        )
    }
}

pub(crate) fn remove(publication: &dyn ConfigurationPublication, oid: u32) -> Result<(), SQLError> {
    let mut next = publication.configurations();
    let Some(config) = next.configuration(oid) else {
        return Ok(());
    };
    let temporary = uqa_sql::catalog::temporary_namespace::is_temporary_schema_name(config.schema);
    if CONFIGURATIONS.iter().any(|installed| installed.oid == oid) {
        next.insert(oid, ConfigurationChange::Removed)?;
    } else {
        next.remove(&oid)?;
    }
    if let Some(catalog) = publication.configuration_catalog().filter(|_| !temporary) {
        persistence::write(catalog, oid, next.get(&oid))?;
    }
    publication.publish_configurations(next);
    Ok(())
}
