//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve selectors while the database owns the DDL transaction. Operations
//! after selection use installation, namespace, instance and role identities.

use super::super::{
    runtime::models::{ModelStep, Request},
    ExtensionContext, StoredExtension,
};
use super::{
    change, error, named_tuples, reassign,
    records::{namespace, Host, Records},
    StoredModelInstance,
};
use crate::{
    catalog::{
        identity::new_nonzero_catalog_identity,
        namespaces::{lock_schema, schema_oid},
    },
    row_locks::RelationLockMode,
    schema::deletion::delete_locked_objects,
    storage_errors::storage_error,
};
use std::num::NonZeroU32;
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};
use uqa_sql::{
    catalog::{
        dependencies::{ObjectAddress, MODEL_INSTANCE_CLASS},
        extensions::{ModelGrant, ModelProcedure},
        roles::{identity::RoleBinding, require_set_role, RoleReference},
        security::{ownership::require_relation_ownership, schema::SchemaACLPrivilege},
        temporary_namespace::is_temporary_schema_name,
    },
    schema::constraint_metadata::CatalogOidClass,
    SQLError,
};

pub(crate) struct ModelStatement {
    procedure: ModelProcedure,
    targets: &'static [uqa_sql::ColumnType],
}

/// Construction follows selection of an exact signature and evaluation of
/// each argument once. There are no output parameters in this family.
pub struct ModelCommand {
    procedure: ModelProcedure,
    arguments: Vec<(Option<String>, Value)>,
}

impl ModelStatement {
    pub(crate) fn bind(
        procedure: ModelProcedure,
        arguments: &[uqa_sql::ir::ScalarCallArgument<'_>],
        types: &[Option<uqa_sql::ColumnType>],
    ) -> Result<Self, SQLError> {
        Ok(Self {
            procedure,
            targets: procedure.parameters(arguments, types)?,
        })
    }

    pub(crate) fn evaluate(
        &self,
        mut arguments: Vec<(Option<String>, Value)>,
        types: &[Option<uqa_sql::ColumnType>],
    ) -> Result<ModelCommand, SQLError> {
        if arguments.len() != self.targets.len() || types.len() != self.targets.len() {
            return Err(SQLError::Internal(
                "model procedure argument count changed".into(),
            ));
        }
        for (((_, value), target), source) in arguments.iter_mut().zip(self.targets).zip(types) {
            *value = uqa_sql::assignment::conversion::convert_value_to_column_type_from(
                std::mem::replace(value, Value::Null),
                target,
                source.as_ref(),
            )?;
        }
        Ok(ModelCommand {
            procedure: self.procedure,
            arguments,
        })
    }
}

fn selector(value: &Value) -> Result<&str, SQLError> {
    match value {
        Value::Str(name) => Ok(name),
        Value::Null => Err(error("22004", "model selector must not be null")),
        _ => Err(error("42804", "model selector must be text")),
    }
}

fn parts(
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<String>>, SQLError> {
    let name = selector(value)?;
    uqa_sql::parse_regobject_name_with_control(name, control)?
        .filter(|parts| {
            !parts.is_empty()
                && parts
                    .iter()
                    .all(|part| !part.is_empty() && !part.contains('\0'))
        })
        .ok_or_else(|| error("42602", format!("invalid model identifier: {name}")))
}

fn local(parts: &[String]) -> Result<&str, SQLError> {
    let [name] = parts else {
        return Err(error("42602", "expected an unqualified identifier"));
    };
    Ok(name)
}

fn missing(name: &str) -> SQLError {
    error(
        "42704",
        format!("data model instance \"{name}\" does not exist"),
    )
}

fn identity(label: &str) -> Result<[u8; 16], SQLError> {
    new_nonzero_catalog_identity("data model instance", label)
        .map_err(|err| storage_error("allocate model identity", &err))
}

impl ExtensionContext<'_> {
    fn model_role(&self, role: &RoleReference) -> Result<RoleBinding, SQLError> {
        let bound = self.roles.bind(role)?;
        self.roles.lock(&bound, RelationLockMode::AccessShare)?;
        Ok(bound)
    }

    fn model_schema(
        &self,
        name: &str,
        privilege: SchemaACLPrivilege,
    ) -> Result<NonZeroU32, SQLError> {
        if is_temporary_schema_name(name) {
            return Err(error(
                "0A000",
                "data model instances require a persistent schema",
            ));
        }
        let catalog = self.objects.catalog;
        let namespace = lock_schema(catalog, self.roles.session, name)?;
        catalog.require_schema_privilege(name, &catalog.current_role(), privilege)?;
        Ok(namespace)
    }

    fn model_name(&self, names: &[String], creating: bool) -> Result<String, SQLError> {
        let catalog = self.objects.catalog;
        let (schema, name) = match names {
            [schema, name] => (schema.clone(), name),
            [name] if creating => (
                catalog
                    .current_schema_name()?
                    .ok_or_else(|| error("3F000", "no schema has been selected to create in"))?,
                name,
            ),
            [name] => {
                let instances = self.registry.model_instances();
                let path = catalog.current_schema_names(true)?;
                let view = catalog.catalog_read_view();
                let mut selected = None;
                for schema in path {
                    if !is_temporary_schema_name(&schema)
                        && instances.contains_key(&StoredModelInstance::key(
                            schema_oid(&view, &schema)?,
                            name,
                        ))
                    {
                        selected = Some(schema);
                        break;
                    }
                }
                (selected.ok_or_else(|| missing(name))?, name)
            }
            _ => {
                return Err(error(
                    "42602",
                    "expected a local or schema-qualified model instance",
                ))
            }
        };
        let privilege = if creating {
            SchemaACLPrivilege::Create
        } else {
            SchemaACLPrivilege::Usage
        };
        let namespace = self.model_schema(&schema, privilege)?;
        Ok(StoredModelInstance::key(namespace, name))
    }

    fn reserve_instance_name(&self, key: &str) -> Result<(), SQLError> {
        named_tuples::lock_name::<StoredModelInstance>(self.roles.session, key)?;
        if self.registry.model_instances().contains_key(key) {
            return Err(error("42710", "data model instance already exists"));
        }
        Ok(())
    }

    fn create_instance(
        &self,
        key: &str,
        definition: &[String],
        configuration: &Value,
    ) -> Result<(), SQLError> {
        let [extension, model] = definition else {
            return Err(error(
                "42602",
                "model definition must be qualified by its extension",
            ));
        };
        let configuration = match configuration {
            Value::JsonB(text) => text,
            Value::Null => return Err(error("22004", "model configuration must not be null")),
            _ => return Err(error("42804", "model configuration must be jsonb")),
        };
        let owner = self.model_role(&self.database.names.current_role())?;
        let installation = named_tuples::with_locked(
            self.roles.session,
            extension,
            || self.registry.installed_extensions(),
            super::super::missing,
            |installation: &StoredExtension| Ok(installation.oid),
        )?
        .ok_or_else(|| super::super::missing(extension))?;
        self.reserve_instance_name(key)?;
        let view = self.objects.catalog.catalog_read_view();
        let definitions = &view.snapshot().definitions;
        let installed = definitions
            .installed_extensions
            .get(extension)
            .filter(|row| row.oid == installation)
            .ok_or_else(|| super::super::missing(extension))?;
        let registered = definitions
            .packages
            .resolve_installation(extension, installed)
            .map_err(|err| error("58P01", err.to_string()))?;
        let export = registered
            .definition()
            .models
            .iter()
            .find(|candidate| candidate.name == *model)
            .ok_or_else(|| {
                error(
                    "42704",
                    format!("extension \"{extension}\" has no data model \"{model}\""),
                )
            })?;
        let runtime = definitions
            .packages
            .model_runtime(&installed.package, export.id)
            .map_err(|err| error("58P01", err.to_string()))?;
        let resources = self.registry.model_resources()?;
        let configuration = serde_json::from_str::<&serde_json::value::RawValue>(configuration)
            .map_err(|_| error("22P02", "invalid input syntax for type json"))?;
        let mut row = StoredModelInstance {
            oid: named_tuples::allocate(
                self.objects.catalog,
                self.roles.session,
                CatalogOidClass::ModelInstance,
            )?,
            object_id: identity("object identity")?,
            schema_generation: identity("schema generation")?,
            index_generation: identity("index generation")?,
            storage_generation: identity("storage generation")?,
            owner: owner.identity(),
            extension: installation,
            export: export.id.0,
            format: export.default_format.0,
            configuration: String::new(),
            grants: Vec::new(),
        };
        let target = namespace(&row)?;
        let host = Host {
            records: Records::current(self.registry),
            source: target,
            target,
            package: &installed.package,
            catalog: &view,
            database: self.session.database_identity()?,
        };
        let cursor = runtime.begin(
            export.default_format,
            configuration,
            Request::Create,
            host,
            resources.memory(),
            resources.cancellation(),
        )?;
        let ModelStep::Complete { host, .. } = cursor.advance()? else {
            return Err(error("XX000", "model creation yielded rows"));
        };
        row.configuration = configuration.get().to_owned();
        change(self.registry, None, Some((key, row)))?;
        host.records.publish(self.registry);
        Ok(())
    }

    fn model_grant(
        &self,
        key: &str,
        mut row: StoredModelInstance,
        operation: &str,
        role: &str,
        grant: bool,
    ) -> Result<(), SQLError> {
        let bound = self.model_role(&RoleReference::from(role))?;
        let view = self.objects.catalog.catalog_read_view();
        let definitions = &view.snapshot().definitions;
        let runtime = definitions
            .packages
            .installed_model(&definitions.installed_extensions, &row)
            .map_err(|err| error("58P01", err.to_string()))?;
        let operation = runtime
            .descriptor
            .format(row.format_id())
            .and_then(|format| format.resolve_operation(operation))
            .ok_or_else(|| error("42704", format!("unknown model operation \"{operation}\"")))?;
        let entry = ModelGrant {
            operation: operation.id.0,
            grantee: bound.identity(),
            grantor: row.owner,
        };
        match (grant, row.grants.binary_search(&entry)) {
            (true, Err(position)) if entry.grantee != row.owner => {
                row.grants.insert(position, entry)
            }
            (false, Ok(position)) => {
                row.grants.remove(position);
            }
            _ => return Ok(()),
        }
        change(self.registry, Some(key), Some((key, row)))
    }

    fn change_model(
        &self,
        key: &str,
        row: StoredModelInstance,
        procedure: ModelProcedure,
        arguments: &[(Option<String>, Value)],
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let (namespace, name) = StoredModelInstance::split_key(key)
            .ok_or_else(|| error("XX001", "invalid model instance key"))?;
        require_relation_ownership(
            name,
            "data model instance",
            self.authority
                .current_user_has_role_identity_privileges(row.owner),
        )?;
        match procedure {
            ModelProcedure::Create => Err(SQLError::Internal(
                "selected an existing instance for creation".into(),
            )),
            ModelProcedure::Drop => {
                let cascade = match arguments.get(1).map(|(_, value)| value) {
                    None => false,
                    Some(Value::Bool(value)) => *value,
                    Some(_) => return Err(error("42804", "CASCADE must be boolean")),
                };
                delete_locked_objects(
                    &self.deletion.catalog_removal_context(),
                    &[ObjectAddress::whole(MODEL_INSTANCE_CLASS, row.oid.get())],
                    cascade,
                )
            }
            ModelProcedure::Rename | ModelProcedure::SetSchema => {
                let destination = parts(&arguments[1].1, control)?;
                let destination = local(&destination)?;
                let next = if procedure == ModelProcedure::Rename {
                    self.model_schema(&self.namespace(namespace)?, SchemaACLPrivilege::Create)?;
                    StoredModelInstance::key(namespace, destination)
                } else {
                    let target = self.model_schema(destination, SchemaACLPrivilege::Create)?;
                    StoredModelInstance::key(target, name)
                };
                if next == key {
                    return Ok(());
                }
                self.reserve_instance_name(&next)?;
                change(self.registry, Some(key), Some((&next, row)))
            }
            ModelProcedure::SetOwner => {
                let role = parts(&arguments[1].1, control)?;
                let next = self.model_role(&RoleReference::from(local(&role)?))?;
                if row.owner == next.identity() {
                    return Ok(());
                }
                if !self.authority.current_user_is_superuser() {
                    require_set_role(
                        &self.roles.roles.role_definitions(),
                        &self.roles.roles.role_memberships(),
                        &self.database.names.current_role(),
                        &next.name,
                    )?;
                    self.objects.catalog.require_schema_privilege(
                        &self.namespace(namespace)?,
                        &next,
                        SchemaACLPrivilege::Create,
                    )?;
                }
                reassign(self.registry, row.oid.get(), next.identity())
            }
            ModelProcedure::Grant | ModelProcedure::Revoke => {
                let operation = parts(&arguments[1].1, control)?;
                let role = parts(&arguments[2].1, control)?;
                self.model_grant(
                    key,
                    row,
                    local(&operation)?,
                    local(&role)?,
                    procedure == ModelProcedure::Grant,
                )
            }
        }
    }

    pub fn execute_model(&self, command: &ModelCommand) -> Result<(), SQLError> {
        let procedure = command.procedure;
        let arguments = &command.arguments;
        self.writer.prepare_writer()?;
        let resources = self.registry.model_resources()?;
        let control = resources.production_control();
        let names = parts(&arguments[0].1, &control)?;
        let creating = procedure == ModelProcedure::Create;
        let key = self.model_name(&names, creating)?;
        if creating {
            let definition = parts(&arguments[1].1, &control)?;
            return self.create_instance(&key, &definition, &arguments[2].1);
        }
        let row = named_tuples::with_locked(
            self.roles.session,
            &key,
            || self.registry.model_instances(),
            |_| missing(&key),
            |row| Ok(row.clone()),
        )?
        .ok_or_else(|| missing(&key))?;
        self.change_model(&key, row, procedure, arguments, &control)
    }
}
