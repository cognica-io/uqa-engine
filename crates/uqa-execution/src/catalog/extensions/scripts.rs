//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{error, ExtensionContext, StoredExtension};
use crate::schema::deletion::catalog_dependencies;
use uqa_sql::{
    ast::Statement,
    catalog::{
        extensions::{ExtensionRegistry, Script},
        roles::RoleIdentity,
        security::database::DatabaseACLPrivilege,
        temporary_namespace::TEMPORARY_SCHEMA_ALIAS,
        PG_CATALOG_SCHEMA,
    },
    expr::quote_ident,
    SQLError,
};

fn substitute(text: &mut String, marker: &str, name: &str) -> Result<(), SQLError> {
    if text.contains(marker) {
        if name.contains(['"', '\'', '\\', '$']) {
            return Err(error(
                "22P02",
                format!("invalid character in extension substitution \"{name}\""),
            ));
        }
        *text = text.replace(marker, &quote_ident(name));
    }
    Ok(())
}
impl ExtensionContext<'_> {
    fn requires_elevation(&self, name: &str, script: &Script<'_>) -> Result<bool, SQLError> {
        if !script.control.superuser || self.authority.current_user_is_superuser() {
            return Ok(false);
        }
        if script.control.trusted {
            match self.database.ensure_database_privilege(
                &self.database.names.current_role(),
                DatabaseACLPrivilege::Create,
            ) {
                Ok(()) => return Ok(true),
                Err(err) if err.sqlstate() == Some("42501") => {}
                Err(err) => return Err(err),
            }
        }
        let action = if script.from.is_some() {
            "update"
        } else {
            "create"
        };
        Err(error(
            "42501",
            format!("permission denied to {action} extension \"{name}\""),
        ))
    }

    pub(super) fn run_script(
        &self,
        name: &str,
        row: &mut StoredExtension,
        script: &Script<'_>,
        packages: &ExtensionRegistry,
    ) -> Result<(), SQLError> {
        let elevated = self.requires_elevation(name, script)?;
        let current = self.database.names.current_role();
        let schema = self.namespace(row.namespace)?;
        let mut path = vec![quote_ident(&schema)];
        let mut text = script.sql.to_owned();
        if !script.control.relocatable {
            substitute(&mut text, "@extschema@", &schema)?;
        }
        substitute(&mut text, "@extowner@", &self.roles.bind(&current)?.name)?;
        let installed = self.registry.installed_extensions();
        for (dependency, &oid) in script.control.requires.iter().zip(&row.prerequisites) {
            let required = if let Some((_, entry)) = installed.by_oid(oid.get()) {
                self.namespace(entry.namespace)?
            } else {
                packages
                    .get(dependency)
                    .and_then(|package| package.definition().control.schema.clone())
                    .ok_or_else(|| {
                        error(
                            "42704",
                            format!("missing required extension \"{dependency}\""),
                        )
                    })?
            };
            if required != PG_CATALOG_SCHEMA {
                path.push(quote_ident(&required));
            }
            substitute(&mut text, &format!("@extschema:{dependency}@"), &required)?;
        }
        path.push(TEMPORARY_SCHEMA_ALIAS.into());
        let _script = self.registry.script_state().enter(row.oid)?;
        let mut scope = self.session.state_guard(true, elevated);
        if elevated {
            self.session.set_current_user(RoleIdentity::BOOTSTRAP)?;
        }
        self.session
            .set_configured_parameter("search_path", &path.join(", "))?;
        self.registry.change(name, Some(row.clone()))?;
        if script.from.is_none() {
            if let Some(description) = script.control.comment.as_deref() {
                crate::catalog::comments::set(
                    self.deletion.catalog_removal_context().comments,
                    uqa_sql::catalog::dependencies::ObjectAddress::whole(
                        uqa_sql::catalog::dependencies::EXTENSION_CLASS,
                        row.oid.get(),
                    ),
                    uqa_sql::ast::RelationPersistence::Permanent,
                    Some(description),
                )?;
            }
        }
        let resources = self.objects.catalog.session.catalog_row_resources()?;
        let control = resources.control();
        let (parsed, _metadata) =
            uqa_sql::parser::with_settings(self.statements.parser_settings(), || {
                uqa_sql::compiler::parse_statements_with_control(&text, &control)
            });
        let (parsed, _reservation) = parsed?.into_parts();
        let mut before = catalog_dependencies(self.objects.catalog)?.extension_objects();
        for command in parsed {
            control.check()?;
            let statement = command.compile()?;
            if matches!(statement, Statement::Transaction(_)) {
                return Err(error(
                    "0A000",
                    "transaction control statements are not allowed within an extension script",
                ));
            }
            self.statements.execute_bound(statement, &[])?;
            // A nested command may have changed the configuration in the same catalog transaction.
            *row = self
                .registry
                .installed_extensions()
                .get(name)
                .ok_or_else(|| super::missing(name))?
                .clone();
            let after = catalog_dependencies(self.objects.catalog)?.extension_objects();
            if before != after {
                row.members.retain(|address| after.contains(address));
                row.members.extend(after.difference(&before).copied());
                row.members.sort_unstable();
                self.registry.change(name, Some(row.clone()))?;
            }
            before = after;
        }
        scope.finish();
        Ok(())
    }
}
