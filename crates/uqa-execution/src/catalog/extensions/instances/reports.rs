//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Snapshot-owned model catalogs. A report retains one catalog key and one
//! position in the current descriptor regardless of the number of instances.
use crate::{catalog::CatalogReadView, PhysicalProjectRows, PhysicalRow, SQLRowStream};
use std::ops::Bound;
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};
use uqa_sql::{
    catalog::extensions::{
        models::{ModelOperation, OperationEffect},
        ModelReport, StoredModelInstance,
    },
    SQLError,
};

fn operation_values(oid: i64, operation: &ModelOperation) -> Result<PhysicalRow, SQLError> {
    let (kind, paths) = match &operation.effect {
        OperationEffect::Scan { paths, .. } => ("scan", paths.len()),
        OperationEffect::Command { .. } => ("command", 0),
    };
    let count = |len| {
        i64::try_from(len)
            .map(Value::Int)
            .map_err(|_| super::error("54000", "model descriptor too large"))
    };
    let documents = operation.documents.as_ref();
    Ok(PhysicalRow::from_values(vec![
        Value::Int(oid),
        Value::Int(i64::from(operation.id.0.get())),
        Value::Str(operation.name.clone()),
        Value::Str(kind.to_owned()),
        count(operation.arguments.len())?,
        count(paths)?,
        documents.map_or(Value::Null, |doc| Value::Str(doc.population.clone())),
        documents.map_or(Value::Null, |doc| Value::Str(doc.mapping.clone())),
    ]))
}

fn instance_values(
    key: &str,
    row: &StoredModelInstance,
    model: &str,
) -> Result<PhysicalRow, SQLError> {
    let (namespace, name) = StoredModelInstance::split_key(key)
        .ok_or_else(|| super::error("XX001", "invalid model name"))?;
    Ok(PhysicalRow::from_values(vec![
        Value::Int(i64::from(row.oid.get())),
        Value::Bytes(row.object_id.to_vec()),
        Value::Int(i64::from(namespace.get())),
        Value::Str(name.to_owned()),
        Value::Int(row.owner.oid),
        Value::Int(i64::from(row.extension.get())),
        Value::Int(i64::from(row.model_id().0.get())),
        Value::Str(model.to_owned()),
        Value::Int(i64::from(row.format.get())),
        Value::Bytes(row.schema_generation.to_vec()),
        Value::Bytes(row.index_generation.to_vec()),
        Value::Bytes(row.storage_generation.to_vec()),
    ]))
}

pub(crate) fn rows(
    catalog: CatalogReadView,
    report: ModelReport,
    control: &ProductionControl<'_>,
) -> PhysicalProjectRows {
    let mut last: Option<Produced<String>> = None;
    let mut position = 0;
    let resources = control.capture();
    SQLRowStream::new(std::iter::from_fn(move || {
        let control = resources.control();
        let defs = &catalog.snapshot().definitions;
        let bound = match &last {
            None => Bound::Unbounded,
            Some(key) if position == 0 => Bound::Excluded(&**key),
            Some(key) => Bound::Included(&**key),
        };

        let retain = |key: &str,
                      last: &mut Option<Produced<String>>,
                      position: usize|
         -> Result<(), SQLError> {
            control.check()?;
            if position == 0 {
                *last = Some(control.copy_text(key)?);
            }
            Ok(())
        };
        match report {
            ModelReport::Statistics => {
                let (key, row) = defs.model_statistics.first_durable_entry_from(bound)?;
                Some((|| {
                    retain(key, &mut last, position)?;
                    let section = entry(&row.sections, &mut position)?;
                    Ok(PhysicalRow::from_values(vec![
                        Value::Int(i64::from(row.oid.get())),
                        Value::Bytes(row.generation.to_vec()),
                        Value::Int(i64::from(section.section.get())),
                        Value::Int(section.records),
                        Value::Int(section.key_bytes),
                        Value::Int(section.value_bytes),
                    ]))
                })())
            }
            ModelReport::Instances | ModelReport::Operations => {
                let (key, row) = defs.model_instances.first_durable_entry_from(bound)?;
                Some((|| {
                    retain(key, &mut last, position)?;
                    let runtime = defs
                        .packages
                        .installed_model(&defs.installed_extensions, row)
                        .map_err(|err| super::error("58P01", err.to_string()))?;
                    let model = runtime.descriptor;
                    if report == ModelReport::Instances {
                        return instance_values(key, row, &model.name);
                    }
                    let operations = &model
                        .format(row.format_id())
                        .ok_or_else(|| super::error("XX001", "missing model format"))?
                        .operations;
                    operation_values(i64::from(row.oid.get()), entry(operations, &mut position)?)
                })())
            }
        }
    }))
}

fn entry<'a, T>(items: &'a [T], position: &mut usize) -> Result<&'a T, SQLError> {
    let current = items
        .get(*position)
        .ok_or_else(|| super::error("XX001", "missing model report entry"))?;
    *position += 1;
    if *position == items.len() {
        *position = 0;
    }
    Ok(current)
}
