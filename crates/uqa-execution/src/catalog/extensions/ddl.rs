//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{error, named_tuples, ExtensionContext, StoredExtension};
use crate::{
    catalog::namespaces::{lock_schema, schema_oid},
    row_locks::{shared_objects::SharedCatalogLock, RelationLockMode},
};
use std::num::NonZeroU32;
use uqa_sql::{
    ast::Statement,
    catalog::{
        dependencies::EXTENSION_CLASS,
        extensions::{ExtensionRegistry, RegisteredExtension, Script},
    },
    schema::constraint_metadata::CatalogOidClass,
    SQLError, SQLNotice,
};

pub(crate) fn unavailable(name: &str) -> SQLError {
    error("0A000", format!("extension \"{name}\" is not available"))
}

fn scripts<'a>(
    package: &'a RegisteredExtension,
    from: Option<&str>,
    version: Option<&str>,
) -> Result<Vec<Script<'a>>, SQLError> {
    let definition = package.definition();
    let name = &definition.name;
    let target = version.unwrap_or(&definition.default_version);
    package.scripts(from, target).ok_or_else(|| {
        let message = match from {
            None => format!("extension \"{name}\" has no installation script nor update path for version \"{target}\""),
            Some(previous) => format!("extension \"{name}\" has no update path from version \"{previous}\" to version \"{target}\""),
        };
        error("22023", message)
    })
}

struct Installation<'a> {
    name: &'a str,
    scripts: std::vec::IntoIter<Script<'a>>,
    row: StoredExtension,
}

impl ExtensionContext<'_> {
    pub(super) fn namespace(&self, oid: NonZeroU32) -> Result<String, SQLError> {
        let view = self.objects.catalog.catalog_read_view();
        for name in view.all_schema_names() {
            if schema_oid(&view, &name)? == oid {
                return Ok(name);
            }
        }
        Err(SQLError::Internal(format!(
            "missing extension namespace {oid}"
        )))
    }

    fn destination(
        &self,
        fixed: Option<&str>,
        requested: Option<&str>,
        cascade: bool,
        name: &str,
    ) -> Result<NonZeroU32, SQLError> {
        let catalog = self.objects.catalog;
        let schema = if let Some(schema) = fixed {
            if !cascade && requested.is_some_and(|target| target != schema) {
                return Err(error(
                    "0A000",
                    format!("extension \"{name}\" must be installed in schema \"{schema}\""),
                ));
            }
            if !catalog.catalog_read_view().has_schema(schema) {
                self.statements.execute_bound(
                    Statement::CreateSchema {
                        name: Some(schema.into()),
                        if_not_exists: false,
                        authorization: None,
                    },
                    &[],
                )?;
            }
            schema.to_owned()
        } else if let Some(schema) = requested {
            schema.into()
        } else {
            catalog
                .current_schema_name()?
                .ok_or_else(|| error("3F000", "no schema has been selected to create in"))?
        };
        lock_schema(catalog, self.roles.session, &schema)
    }

    fn installation<'a>(
        &self,
        package: &'a RegisteredExtension,
        requested: Option<&str>,
        version: Option<&str>,
        cascade: bool,
    ) -> Result<Installation<'a>, SQLError> {
        let name = &package.definition().name;
        let plan = scripts(package, None, version)?;
        let first = plan
            .first()
            .expect("installation starts with an install script");
        let namespace =
            self.destination(first.control.schema.as_deref(), requested, cascade, name)?;
        let owner = self.roles.bind(&self.database.names.current_role())?;
        self.roles.lock(&owner, RelationLockMode::AccessShare)?;
        let row = StoredExtension {
            oid: named_tuples::allocate(
                self.objects.catalog,
                self.roles.session,
                CatalogOidClass::Extension,
            )?,
            namespace,
            owner: owner.identity(),
            relocatable: first.control.relocatable,
            version: first.to.into(),
            package: package.package().key.clone(),
            contract: package.package().contract(),
            prerequisites: Vec::new(),
            members: Vec::new(),
            configuration: Vec::new(),
        };
        Ok(Installation {
            name,
            scripts: plan.into_iter(),
            row,
        })
    }

    pub(super) fn install(
        &self,
        name: &str,
        if_not_exists: bool,
        requested: Option<&str>,
        version: Option<&str>,
        cascade: bool,
    ) -> Result<(), SQLError> {
        named_tuples::lock_name::<StoredExtension>(self.roles.session, name)?;
        let view = self.objects.catalog.catalog_read_view();
        let registry = &view.snapshot().definitions.packages;
        let package = registry.get(name).ok_or_else(|| unavailable(name))?;
        if package.bootstrap().is_some() || self.registry.installed_extensions().contains_key(name)
        {
            let message = format!("extension \"{name}\" already exists");
            if !if_not_exists {
                return Err(error("42710", message));
            }
            self.notices
                .notice(SQLNotice::notice(format!("{message}, skipping")).with_sqlstate("42710"));
            return Ok(());
        }
        let installation = self.installation(package, requested, version, cascade)?;
        self.apply(registry, installation, requested, cascade)
    }

    pub(super) fn update(&self, name: &str, version: Option<&str>) -> Result<(), SQLError> {
        let mut row = self.selected(name)?;
        row.prerequisites.clear();
        let view = self.objects.catalog.catalog_read_view();
        let registry = &view.snapshot().definitions.packages;
        let package = registry.get(name).ok_or_else(|| unavailable(name))?;
        let updates = scripts(package, Some(&row.version), version)?;
        if updates.is_empty() {
            self.notices.notice(
                SQLNotice::notice(format!(
                    "version \"{}\" of extension \"{name}\" is already installed",
                    row.version
                ))
                .with_sqlstate("00000"),
            );
            return Ok(());
        }
        self.apply(
            registry,
            Installation {
                name,
                scripts: updates.into_iter(),
                row,
            },
            None,
            false,
        )
    }

    /// The sealed prerequisite graph is acyclic. Suspend the current script
    /// while a missing prerequisite installs, without recursing on the host stack.
    fn apply<'a>(
        &self,
        registry: &'a ExtensionRegistry,
        root: Installation<'a>,
        requested: Option<&str>,
        cascade: bool,
    ) -> Result<(), SQLError> {
        let mut pending = vec![root];
        while let Some(current) = pending.last_mut() {
            let Some(script) = current.scripts.as_slice().first() else {
                pending.pop();
                continue;
            };
            if let Some(required) = script.control.requires.get(current.row.prerequisites.len()) {
                let dependency = registry
                    .get(required)
                    .ok_or_else(|| unavailable(required))?;
                if let Some(builtin) = dependency.bootstrap() {
                    current
                        .row
                        .prerequisites
                        .push(NonZeroU32::new(builtin.oid).expect("bootstrap OID"));
                    continue;
                }
                named_tuples::lock_name::<StoredExtension>(self.roles.session, required)?;
                if let Some(row) = self.registry.installed_extensions().get(required) {
                    let guard = self.roles.session.acquire_shared_catalog(
                        SharedCatalogLock::Object {
                            class_id: EXTENSION_CLASS,
                            oid: row.oid.get(),
                        },
                        RelationLockMode::AccessShare,
                    )?;
                    guard.retain();
                    current.row.prerequisites.push(row.oid);
                    continue;
                }
                if !cascade {
                    return Err(error(
                        "42704",
                        format!("required extension \"{required}\" is not installed"),
                    ));
                }
                self.notices.notice(
                    SQLNotice::notice(format!("installing required extension \"{required}\""))
                        .with_sqlstate("00000"),
                );
                pending.push(self.installation(dependency, requested, None, true)?);
                continue;
            }
            let script = current.scripts.next().expect("selected script");
            current.row.relocatable = script.control.relocatable;
            current.row.version = script.to.into();
            self.run_script(current.name, &mut current.row, &script, registry)?;
            current.row.prerequisites.clear();
        }
        Ok(())
    }
}
