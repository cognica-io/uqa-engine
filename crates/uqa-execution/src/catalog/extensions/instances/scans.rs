//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve the instance and operation from the statement catalog. A stored
//! address never falls back to a search path after a rename or replacement.
use super::{commands, error, StoredModelInstance};
use crate::catalog::{context::CatalogContext, namespaces::schema_oid, CatalogReadView};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    catalog::{
        extensions::{
            models::{FieldDomain, OperationEffect, OperationID},
            BoundModelScan, ModelSignature, ScanRequest,
        },
        security::schema::SchemaACLPrivilege,
        temporary_namespace::is_temporary_schema_name,
    },
    ColumnType, SQLError,
};

use super::super::runtime::models::ModelRuntime;
use uqa_sql::catalog::extensions::models::{AccessPathID, ModelField, ModelOperation};
use uqa_sql::catalog::extensions::models::{
    ModelGenerations, ModelSourceVisitor, PlanningDefinition,
};

pub(crate) struct SelectedScan<'a> {
    pub(super) runtime: ModelRuntime<'a>,
    pub(super) package: &'a str,
    pub(crate) operation: &'a ModelOperation,
    pub(crate) columns: &'a [ModelField],
    pub(super) default_path: AccessPathID,
}

impl CatalogReadView {
    fn bound_model_instance(
        &self,
        bound: BoundModelScan,
    ) -> Result<(&str, &StoredModelInstance), SQLError> {
        let (key, row) = self
            .snapshot()
            .definitions
            .model_instances
            .by_oid(bound.oid.get())
            .filter(|(_, row)| row.object_id == bound.object_id)
            .ok_or_else(|| error("42704", "selected model instance no longer exists"))?;
        if row.schema_generation != bound.schema_generation {
            return Err(error("0A000", "model schema has changed since binding"));
        }
        Ok((key, row))
    }

    pub(crate) fn bound_scan(
        &self,
        bound: BoundModelScan,
    ) -> Result<(&str, &StoredModelInstance, SelectedScan<'_>), SQLError> {
        let (key, row) = self.bound_model_instance(bound)?;
        let scan = self.scan_operation(row, Selection::Bound(OperationID(bound.operation)))?;
        Ok((key, row, scan))
    }

    fn scan_operation(
        &self,
        row: &StoredModelInstance,
        operation: Selection<'_>,
    ) -> Result<SelectedScan<'_>, SQLError> {
        let definitions = &self.snapshot().definitions;
        let installed = &definitions.installed_extensions;
        let (_, extension) = installed
            .by_oid(row.extension.get())
            .ok_or_else(|| error("XX001", "missing model installation"))?;
        let runtime = definitions
            .packages
            .installed_model(installed, row)
            .map_err(|err| error("58P01", err.to_string()))?;
        let format = runtime
            .descriptor
            .format(row.format_id())
            .ok_or_else(|| error("XX001", "missing model format"))?;
        let operation = match operation {
            Selection::Name(name) => format.resolve_operation(name),
            Selection::Bound(id) => format.operation(id),
        }
        .ok_or_else(|| error("42704", "no such model operation"))?;
        let OperationEffect::Scan {
            columns,
            default_path,
            ..
        } = &operation.effect
        else {
            return Err(error(
                "42809",
                "model command cannot be used as a row source",
            ));
        };
        Ok(SelectedScan {
            runtime,
            package: &extension.package,
            operation,
            columns,
            default_path: *default_path,
        })
    }
    fn field_type(
        &self,
        package: &str,
        domain: FieldDomain,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<ColumnType>, SQLError> {
        control.check()?;
        let key = match domain {
            FieldDomain::Builtin(oid) => {
                let ty = uqa_sql::catalog::type_metadata::builtin_scalar_type(oid)
                    .ok_or_else(|| error("42704", "missing model field type"))?;
                return Ok(ty.clone_with_control(control)?);
            }
            FieldDomain::Export(key) => key,
        };
        let shell = self.model_field_type(package, key, control)?;
        Ok(shell.column_type_with_control(control)?)
    }

    pub(super) fn model_field_type(
        &self,
        package: &str,
        key: uqa_sql::catalog::extensions::TypeExportKey,
        control: &ProductionControl<'_>,
    ) -> Result<&uqa_sql::catalog::shell_type::StoredShellType, SQLError> {
        let mut selected = None;
        for shell in self.shells() {
            control.check()?;
            let Some(definition) = shell.definition.as_ref() else {
                continue;
            };
            let export = self.type_function_export(definition.metadata.io.input)?;
            if export.extension.package().key == package
                && export.descriptor.id == key
                && selected.replace(shell).is_some()
            {
                return Err(error(
                    "42725",
                    "model field export has more than one installed SQL type",
                ));
            }
        }
        selected.ok_or_else(|| error("42704", "model field export has no installed SQL type"))
    }
}

impl CatalogReadView {
    pub fn visit_model_source(
        &self,
        target: BoundModelScan,
        visit: &mut ModelSourceVisitor<'_>,
    ) -> Result<(), SQLError> {
        let (_, row, scan) = self.bound_scan(target)?;
        let definition = self.planning_definition(target, row, &scan)?;
        visit(definition, scan.runtime.optimizer()?)
    }

    pub(super) fn planning_definition<'a>(
        &'a self,
        target: BoundModelScan,
        row: &'a StoredModelInstance,
        scan: &SelectedScan<'a>,
    ) -> Result<PlanningDefinition<'a>, SQLError> {
        let definitions = &self.snapshot().definitions;
        let identity = definitions
            .packages
            .artifact(scan.package)
            .ok_or_else(|| error("58P01", "missing model implementation"))?;
        let statistics = definitions
            .model_statistics
            .by_oid(row.oid.get())
            .map(|(_, stats)| stats);
        if statistics.is_some_and(|stats| {
            stats.object_id != row.object_id || stats.index_generation != row.index_generation
        }) {
            return Err(error(
                "XX001",
                "model statistics refer to a different index generation",
            ));
        }
        Ok(PlanningDefinition {
            target,
            package: scan.package,
            model: scan.runtime.descriptor,
            operation: scan.operation,
            configuration: &row.configuration,
            generations: ModelGenerations {
                contract: identity.contract,
                artifact: identity.artifact,
                model: row.model_id(),
                format: row.format_id(),
                storage: row.storage_generation,
                index: row.index_generation,
                statistics: statistics.map(|stats| stats.generation),
            },
            statistics,
        })
    }
}

enum Selection<'a> {
    Name(&'a str),
    Bound(OperationID),
}

impl CatalogContext<'_> {
    pub fn model_signature(
        &self,
        request: ScanRequest<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<ModelSignature, SQLError> {
        let view = self.catalog_read_view();
        let definitions = &view.snapshot().definitions;
        let instances = &definitions.model_instances;
        let selected;
        let (row, operation) = match request {
            ScanRequest::Select {
                instance,
                operation,
            } => {
                let parts = commands::parts(instance, control)?;
                let (schema, name) = commands::model_name_parts(self, &parts, false)?;
                if is_temporary_schema_name(&schema) || !view.has_schema(&schema) {
                    return Err(commands::missing(name));
                }
                self.require_schema_privilege(
                    &schema,
                    &self.current_role(),
                    SchemaACLPrivilege::Usage,
                )?;
                let key = StoredModelInstance::key(schema_oid(&view, &schema)?, name);
                let row = instances.get(&key).ok_or_else(|| commands::missing(name))?;
                selected = commands::parts(operation, control)?;
                (row, Selection::Name(commands::local(&selected)?))
            }
            ScanRequest::Bound(bound) => (
                view.bound_model_instance(bound)?.1,
                Selection::Bound(OperationID(bound.operation)),
            ),
        };
        let selected = view.scan_operation(row, operation)?;
        let operation = selected.operation;
        let columns = selected.columns;
        let target = BoundModelScan {
            oid: row.oid,
            object_id: row.object_id,
            schema_generation: row.schema_generation,
            operation: operation.id.0,
        };
        let mut names = ProductionVec::new(*control);
        let mut types = ProductionVec::new(*control);
        let mut parameters = ProductionVec::new(*control);
        for selector in ModelSignature::SELECTORS {
            parameters.push_produced(control.finish(selector, control.empty_reservation())?)?;
        }
        for field in &operation.arguments {
            parameters.push_produced(view.field_type(
                selected.package,
                field.domain,
                control,
            )?)?;
        }
        for column in columns {
            names.push_produced(control.copy_text(&column.name)?)?;
            types.push_produced(view.field_type(selected.package, column.domain, control)?)?;
        }
        Ok(ModelSignature {
            target,
            columns: names.finish()?,
            types: types.finish()?,
            parameters: parameters.finish()?,
        })
    }
}
