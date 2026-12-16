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
    ast::{TextSearchObjectKind, TextSearchOption, TextSearchStmt},
    catalog::{
        dependencies::{ObjectAddress, TEXT_SEARCH_CONFIG_CLASS},
        roles::memberships::role_inherits_with_control,
        text_search::{
            definitions::{
                Configuration, TextSearchChange, TextSearchDefinitions, TextSearchObjectRef,
            },
            DEFAULT_PARSER_OID,
        },
    },
    SQLError, SQLNotice,
};
use uqa_storage::CatalogFacade;

pub trait TextSearchPublication {
    fn text_search_definitions(&self) -> TextSearchDefinitions;
    fn text_search_catalog(&self) -> Option<&dyn CatalogFacade>;
    fn publish_text_search_definitions(&self, next: TextSearchDefinitions);
}

pub struct TextSearchContext<'a> {
    pub catalog: CatalogContext<'a>,
    pub creation: RelationCreationContext<'a>,
    pub writer: &'a dyn SchemaStatementWriter,
    pub publication: &'a dyn TextSearchPublication,
    pub deletion: &'a dyn CatalogRemovalInputs,
    pub notices: &'a dyn CatalogNotices,
    pub cancellation: &'a CancellationToken,
}

pub trait TextSearchTransactions {
    fn execute_text_search(&self, stmt: &TextSearchStmt) -> Result<(), SQLError>;
}

fn error(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}

use super::named_tuples::duplicate;

impl TextSearchContext<'_> {
    pub fn execute(&self, stmt: &TextSearchStmt) -> Result<(), SQLError> {
        let budget = self.publication.text_search_definitions().budget().clone();
        let control = ProductionControl::new(&budget, self.cancellation, self.cancellation);
        self.writer.prepare_writer()?;
        match stmt {
            TextSearchStmt::Create { name, options } => self.create(name, options, &control),
            TextSearchStmt::Map {
                name,
                tokens,
                change,
            } => self.change_mappings(name, tokens, change, &control),
            TextSearchStmt::Drop {
                kind,
                names,
                if_exists,
                cascade,
            } => self.drop_objects(*kind, names, *if_exists, *cascade, &control),
        }
    }

    fn resolve_object(
        &self,
        kind: TextSearchObjectKind,
        name: &[String],
        control: &ProductionControl<'_>,
    ) -> Result<u32, SQLError> {
        NamespacedObject::from(kind).require_oid(&self.catalog, name, control)
    }

    fn lock_object(
        &self,
        kind: TextSearchObjectKind,
        name: &[String],
        mode: RelationLockMode,
        control: &ProductionControl<'_>,
    ) -> Result<u32, SQLError> {
        NamespacedObject::from(kind).lock(&self.catalog, self.creation.locks, name, mode, control)
    }

    fn require_owner(
        &self,
        kind: TextSearchObjectKind,
        object: TextSearchObjectRef<'_>,
        name: &[String],
        schema_owner_may_drop: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let catalog = self.catalog.catalog_read_view();
        let definitions = &catalog.snapshot().definitions;
        let current = self.catalog.current_role();
        let owns = |owner| {
            role_inherits_with_control(&definitions.roles, definitions, &current, &owner, control)
        };
        if owns(object.owner)? {
            return Ok(());
        }
        if schema_owner_may_drop {
            if let Some(schema) = self.catalog.schema_security_for_privilege(object.schema) {
                if owns(schema.role_owner)? {
                    return Ok(());
                }
            }
        }
        Err(error(
            "42501",
            format!("must be owner of {} {}", kind.description(), name.join(".")),
        ))
    }

    fn sources(
        &self,
        options: &[TextSearchOption],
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
                    copy = Some(self.resolve_object(
                        TextSearchObjectKind::Configuration,
                        name,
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
        options: &[TextSearchOption],
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let (target, identity) = self.creation.named_object_target(name, control)?;
        let source = self.sources(options, control)?;
        let roles = RoleLockContext {
            roles: self.creation.roles,
            session: self.creation.locks,
        };
        let owner = roles.bind(&self.catalog.current_role())?;
        roles.lock(&owner, RelationLockMode::AccessShare)?;
        let existing = self.reserve_configuration(&target, &identity)?;
        let mappings = match source {
            Some(oid) => existing
                .configuration(oid)
                .ok_or_else(|| error("42704", "text search configuration disappeared"))?
                .copy_mappings(control)?,
            None => ProductionVec::new(*control).finish()?,
        };
        let oid = reserve_new_catalog_oid(
            self.creation.locks,
            TEXT_SEARCH_CONFIG_CLASS,
            "text search configuration",
            |oid| {
                Ok(u32::try_from(oid).is_ok_and(|id| {
                    self.publication
                        .text_search_definitions()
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
            mappings,
        )
    }

    pub(crate) fn reassign_configuration(
        &self,
        oid: u32,
        owner: &uqa_sql::catalog::roles::identity::RoleBinding,
    ) -> Result<(), SQLError> {
        let initial = self.publication.text_search_definitions();
        let config = initial
            .configuration(oid)
            .ok_or_else(|| error("42704", "text search configuration disappeared"))?;
        if config.owner == owner.identity() {
            return Ok(());
        }
        let control =
            ProductionControl::new(initial.budget(), self.cancellation, self.cancellation);
        let current = self.catalog.current_role();
        {
            let definitions = self.creation.roles.role_definitions();
            uqa_sql::catalog::roles::require_set_role(
                &definitions,
                &self.creation.roles.role_memberships(),
                &current,
                owner.require_name(&definitions)?,
            )?;
            if !uqa_sql::catalog::roles::memberships::role_is_superuser(&definitions, &current) {
                crate::catalog::namespaces::require_schema_privilege_with_control(
                    &self.catalog.catalog_read_view(),
                    &self.creation.state.temporary_schema_name(),
                    config.schema,
                    &owner.identity(),
                    uqa_sql::catalog::security::schema::SchemaACLPrivilege::Create,
                    &control,
                )?;
            }
        }
        self.define(
            oid,
            config.identity(),
            owner.identity(),
            config.parser,
            config.copy_mappings(&control)?,
        )
    }

    pub fn relocate_schema(&self, source: &str, destination: &str) -> Result<(), SQLError> {
        let initial = self.publication.text_search_definitions();
        for entry in initial.configurations() {
            self.cancellation.check()?;
            if entry.schema == source {
                self.relocate_member(
                    ObjectAddress::whole(TEXT_SEARCH_CONFIG_CLASS, entry.oid),
                    source,
                    destination,
                )?;
            }
        }
        Ok(())
    }

    fn reserve_configuration(
        &self,
        target: &str,
        identity: &RelationIdentity,
    ) -> Result<TextSearchDefinitions, SQLError> {
        let guard = self.creation.locks.acquire_shared_catalog(
            SharedCatalogLock::Name {
                class_id: TEXT_SEARCH_CONFIG_CLASS,
                name: target,
            },
            RelationLockMode::AccessExclusive,
        )?;
        self.creation.locks.refresh_shared_catalog()?;
        let existing = self.publication.text_search_definitions();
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
        Ok(existing)
    }

    pub(crate) fn relocate_member(
        &self,
        address: ObjectAddress,
        source: &str,
        destination: &str,
    ) -> Result<bool, SQLError> {
        if address.class_id != TEXT_SEARCH_CONFIG_CLASS {
            return Ok(false);
        }
        let guard = self.creation.locks.acquire_shared_catalog(
            SharedCatalogLock::Object {
                class_id: address.class_id,
                oid: address.object_id,
            },
            RelationLockMode::AccessExclusive,
        )?;
        self.creation.locks.refresh_shared_catalog()?;
        let current = self.publication.text_search_definitions();
        let Some(config) = current
            .configuration(address.object_id)
            .filter(|cfg| cfg.schema == source)
        else {
            return Ok(false);
        };
        guard.retain();
        let identity = RelationIdentity::new(destination, config.name);
        self.reserve_configuration(&identity.qualified_name(), &identity)?;
        let control =
            ProductionControl::new(current.budget(), self.cancellation, self.cancellation);
        self.define(
            config.oid,
            identity,
            config.owner,
            config.parser,
            config.copy_mappings(&control)?,
        )?;
        Ok(true)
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
        let mut next = self.publication.text_search_definitions();
        let key = TextSearchObjectKind::Configuration.address(oid);
        next.insert(key, TextSearchChange::Configuration(cfg))?;
        if let Some(catalog) = self
            .publication
            .text_search_catalog()
            .filter(|_| !temporary)
        {
            persistence::write(catalog, key, next.get(&key))?;
        }
        self.publication.publish_text_search_definitions(next);
        Ok(())
    }

    fn drop_objects(
        &self,
        kind: TextSearchObjectKind,
        names: &[Vec<String>],
        if_exists: bool,
        cascade: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let mut originals = Vec::with_capacity(names.len());
        for name in names {
            let oid = match self.lock_object(kind, name, RelationLockMode::AccessExclusive, control)
            {
                Ok(oid) => oid,
                Err(err) if if_exists && matches!(err.sqlstate(), Some("42704" | "3F000")) => {
                    self.notices
                        .notice(SQLNotice::notice(format!("{err}, skipping")));
                    continue;
                }
                Err(err) => return Err(err),
            };
            let key = kind.address(oid);
            let registry = self.publication.text_search_definitions();
            let object = registry
                .object(key)
                .ok_or_else(|| NamespacedObject::from(kind).missing(name, control))?;
            self.require_owner(kind, object, name, true, control)?;
            originals.push(key);
        }
        perform_deletion(
            &self.deletion.catalog_removal_context(),
            |_| Ok(originals.clone()),
            cascade,
        )
    }
}

pub(crate) fn remove(
    publication: &dyn TextSearchPublication,
    key: ObjectAddress,
) -> Result<(), SQLError> {
    let kind = TextSearchObjectKind::from_address(key)
        .ok_or_else(|| SQLError::Internal("invalid text search deletion address".into()))?;
    let mut next = publication.text_search_definitions();
    let Some(object) = next.object(key) else {
        return Ok(());
    };
    let temporary = uqa_sql::catalog::temporary_namespace::is_temporary_schema_name(object.schema);
    if kind.is_installed(key.object_id) {
        next.insert(key, TextSearchChange::Removed)?;
    } else {
        next.remove(&key)?;
    }
    if let Some(catalog) = publication.text_search_catalog().filter(|_| !temporary) {
        persistence::write(catalog, key, next.get(&key))?;
    }
    publication.publish_text_search_definitions(next);
    Ok(())
}
