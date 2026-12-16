//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Model commands retain the DDL identity while the selected runtime reads
//! and changes data through the current SQL participant.

use super::super::{
    runtime::models::{ModelStep, Request},
    ExtensionContext,
};
use super::{
    change, error,
    records::{namespace, Host, Records},
    StoredModelInstance,
};
use crate::row_locks::{shared_objects::SharedCatalogLock, RelationLockMode};
use std::num::NonZeroU32;
use uqa_core::Value;
use uqa_sql::{
    catalog::{dependencies::MODEL_INSTANCE_CLASS, extensions::models::ModelFormatID},
    SQLError,
};

impl ExtensionContext<'_> {
    /// Readers and writers retain a shared lock on the object incarnation.
    /// Replacement and drop require the conflicting exclusive object lock.
    pub(super) fn apply_model(
        &self,
        key: &str,
        operation: &str,
        payload: &Value,
    ) -> Result<(), SQLError> {
        let selected = self.registry.model_instances();
        let previous = selected
            .get(key)
            .ok_or_else(|| super::commands::missing(key))?;
        let guard = self.roles.session.acquire_shared_catalog(
            SharedCatalogLock::Object {
                class_id: MODEL_INSTANCE_CLASS,
                oid: previous.oid.get(),
            },
            RelationLockMode::RowExclusive,
        )?;
        self.roles.session.refresh_shared_catalog()?;
        let view = self.objects.catalog.catalog_read_view();
        let definitions = &view.snapshot().definitions;
        let row = definitions
            .model_instances
            .get(key)
            .filter(|row| row.object_id == previous.object_id)
            .ok_or_else(|| super::commands::missing(key))?;
        guard.retain();
        let runtime = definitions
            .packages
            .installed_model(&definitions.installed_extensions, row)
            .map_err(|err| error("58P01", err.to_string()))?;
        let selected = runtime
            .descriptor
            .format(row.format_id())
            .and_then(|format| format.resolve_operation(operation))
            .ok_or_else(|| error("42704", format!("unknown model operation \"{operation}\"")))?;
        row.require_operation(selected.id, self.authority)?;
        let records = self.run_model(
            row,
            row,
            Request::Apply {
                operation: selected.id,
                arguments: std::slice::from_ref(payload),
            },
        )?;
        records.publish(self.registry);
        Ok(())
    }

    pub(super) fn upgrade_model(
        &self,
        key: &str,
        row: &StoredModelInstance,
        format: &Value,
        configuration: &Value,
    ) -> Result<(), SQLError> {
        let Value::Int(version) = format else {
            return Err(error("42804", "model format must be an integer"));
        };
        let to = u32::try_from(*version)
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or_else(|| error("22023", "invalid model format"))?;
        let mut next = row.clone();
        next.format = to;
        super::commands::configuration_value(configuration)?.clone_into(&mut next.configuration);
        next.schema_generation = super::commands::identity("schema generation")?;
        next.index_generation = super::commands::identity("index generation")?;
        next.storage_generation = super::commands::identity("storage generation")?;
        let mut candidate = self.run_model(
            row,
            &next,
            Request::Migrate {
                from: row.format_id(),
                configuration: row.configuration()?,
            },
        )?;
        candidate.retire(row, self.registry)?;
        change(self.registry, Some(key), Some((key, next)))?;
        candidate.publish(self.registry);
        Ok(())
    }

    pub(super) fn run_model(
        &self,
        previous: &StoredModelInstance,
        next: &StoredModelInstance,
        request: Request<'_>,
    ) -> Result<Records, SQLError> {
        let view = self.objects.catalog.catalog_read_view();
        let definitions = &view.snapshot().definitions;
        let installed = &definitions.installed_extensions;
        let installation = installed
            .by_oid(next.extension.get())
            .ok_or_else(|| error("XX001", "missing model installation"))?
            .1;
        let runtime = definitions
            .packages
            .installed_model(installed, next)
            .map_err(|err| error("58P01", err.to_string()))?;
        let format = runtime
            .descriptor
            .format(ModelFormatID(next.format))
            .ok_or_else(|| error("22023", "unknown model format"))?;
        if matches!(request, Request::Migrate { .. })
            && next
                .grants
                .iter()
                .any(|grant| format.operation(grant.operation_id()).is_none())
        {
            return Err(error(
                "2BP01",
                "target format does not preserve a granted operation",
            ));
        }
        let resources = self.registry.model_resources()?;
        let host = Host {
            records: Records::current(self.registry),
            source: namespace(previous)?,
            target: namespace(next)?,
            package: &installation.package,
            catalog: &view,
            database: self.session.database_identity()?,
        };
        let cursor = runtime.begin(
            next.format_id(),
            next.configuration()?,
            request,
            host,
            resources.memory(),
            resources.cancellation(),
        )?;
        let ModelStep::Complete { host, .. } = cursor.advance()? else {
            return Err(error("XX000", "model command yielded rows"));
        };
        Ok(host.records)
    }
}
