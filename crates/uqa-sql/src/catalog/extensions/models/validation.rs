//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reject incomplete schemas and impossible requests before publishing a registry.
use super::{
    FieldDomain, ModelExport, ModelField, ModelFormat, OperationEffect, PackageError, SectionKind,
    TypeExportKey,
};
use crate::catalog::{
    name::valid_stored_identifier,
    type_metadata::{builtin_scalar_type, routine_pseudo_type_name},
};
use std::collections::BTreeSet;

fn unique<T: Ord + std::fmt::Debug>(
    kind: &'static str,
    items: impl IntoIterator<Item = T>,
) -> Result<BTreeSet<T>, PackageError> {
    let mut seen = BTreeSet::new();
    for id in items {
        if seen.contains(&id) {
            return Err(PackageError::Duplicate(kind, format!("{id:?}")));
        }
        seen.insert(id);
    }
    Ok(seen)
}

fn names<'a>(kind: &'static str, names: impl Iterator<Item = &'a str>) -> Result<(), PackageError> {
    for name in unique(kind, names)? {
        if !valid_stored_identifier(name) {
            return Err(PackageError::Invalid(kind, name.to_owned()));
        }
    }
    Ok(())
}

fn fields(list: &[ModelField], exports: &BTreeSet<TypeExportKey>) -> Result<(), PackageError> {
    names("field name", list.iter().map(|field| field.name.as_str()))?;
    for field in list {
        match field.domain {
            FieldDomain::Builtin(oid)
                if builtin_scalar_type(oid).is_none()
                    || routine_pseudo_type_name(i64::from(oid)).is_some() =>
            {
                return Err(PackageError::Invalid("model field type", oid.to_string()))
            }
            FieldDomain::Export(id) if !exports.contains(&id) => {
                return Err(PackageError::Missing("model type export", id.0.to_string()))
            }
            _ => {}
        }
    }
    Ok(())
}

impl ModelExport {
    pub(in crate::catalog::extensions) fn validate_exports(
        extensions: &[super::super::SQLExtension],
    ) -> Result<(), PackageError> {
        unique(
            "model export",
            extensions
                .iter()
                .flat_map(|e| e.models.iter().map(|model| model.id)),
        )?;
        for extension in extensions.iter().filter(|e| !e.models.is_empty()) {
            names(
                "model name",
                extension.models.iter().map(|model| model.name.as_str()),
            )?;
            let exports = extension.types.iter().map(|ty| ty.id).collect();
            for model in &extension.models {
                model.validate(&exports)?;
            }
        }
        Ok(())
    }

    fn validate(&self, exports: &BTreeSet<TypeExportKey>) -> Result<(), PackageError> {
        if self.semantic_revision.is_empty() || self.semantic_revision.contains('\0') {
            return Err(PackageError::Invalid(
                "model semantic revision",
                self.name.clone(),
            ));
        }
        let limits = &self.limits;
        if limits.batch_bytes > limits.invocation_bytes
            || limits.configuration_bytes > limits.invocation_bytes
        {
            return Err(PackageError::Invalid(
                "model allocation limits",
                self.name.clone(),
            ));
        }
        let formats = unique("model format", self.formats.iter().map(|format| format.id))?;
        if !formats.contains(&self.default_format) {
            return Err(PackageError::Missing(
                "default model format",
                self.default_format.0.to_string(),
            ));
        }
        for migration in unique("model migration", self.migrations.iter())? {
            if migration.from == migration.to
                || !formats.contains(&migration.from)
                || !formats.contains(&migration.to)
            {
                return Err(PackageError::Invalid(
                    "model migration",
                    format!("{} to {}", migration.from.0, migration.to.0),
                ));
            }
        }
        for format in &self.formats {
            format.validate(exports, limits.batch_bytes.get())?;
        }
        Ok(())
    }
}

impl ModelFormat {
    fn validate(&self, exports: &BTreeSet<TypeExportKey>, batch: u32) -> Result<(), PackageError> {
        let sections = unique("model section", self.sections.iter().map(|s| s.id))?;
        if self
            .sections
            .iter()
            .filter(|s| s.kind == SectionKind::Entities)
            .count()
            != 1
        {
            return Err(PackageError::Invalid(
                "model entity section",
                self.id.0.to_string(),
            ));
        }
        for section in &self.sections {
            if section.kind == SectionKind::Counter
                && usize::try_from(section.value_bytes.get()) != Ok(size_of::<i64>())
            {
                return Err(PackageError::Invalid(
                    "counter width",
                    section.id.0.to_string(),
                ));
            }
            if section
                .key_bytes
                .get()
                .checked_add(section.value_bytes.get())
                .is_none_or(|n| n > batch)
            {
                return Err(PackageError::Invalid(
                    "model record size",
                    section.id.0.to_string(),
                ));
            }
        }
        if self.operations.is_empty() {
            return Err(PackageError::Missing(
                "model operations",
                self.id.0.to_string(),
            ));
        }
        unique("model operation", self.operations.iter().map(|op| op.id))?;
        names(
            "operation name",
            self.operations.iter().map(|op| op.name.as_str()),
        )?;
        for op in &self.operations {
            op.validate(exports, &sections)?;
        }
        Ok(())
    }
}

impl super::ModelOperation {
    fn validate(
        &self,
        exports: &BTreeSet<TypeExportKey>,
        sections: &BTreeSet<super::SectionID>,
    ) -> Result<(), PackageError> {
        fields(&self.arguments, exports)?;
        if let Some(documents) = &self.documents {
            if !matches!(self.effect, OperationEffect::Scan { .. })
                || !valid_stored_identifier(&documents.population)
                || !valid_stored_identifier(&documents.mapping)
            {
                return Err(PackageError::Invalid(
                    "document projection",
                    self.name.clone(),
                ));
            }
        }
        match &self.effect {
            OperationEffect::Command { result } => fields(std::slice::from_ref(result), exports)?,
            OperationEffect::Scan {
                columns,
                paths,
                default_path,
            } => {
                if columns.is_empty() {
                    return Err(PackageError::Missing("scan columns", self.name.clone()));
                }
                fields(columns, exports)?;
                if !unique("model access path", paths.iter().map(|path| path.id))?
                    .contains(default_path)
                {
                    return Err(PackageError::Missing(
                        "default access path",
                        self.name.clone(),
                    ));
                }
                for path in paths {
                    if !sections.contains(&path.section) {
                        return Err(PackageError::Missing(
                            "access path section",
                            path.section.0.to_string(),
                        ));
                    }
                    positions(
                        "access path arguments",
                        path.required_arguments.iter().copied(),
                        self.arguments.len(),
                    )?;
                    positions(
                        "access path ordering",
                        path.ordering.iter().map(|order| order.position),
                        columns.len(),
                    )?;
                }
            }
        }
        Ok(())
    }
}

fn positions(
    kind: &'static str,
    values: impl Iterator<Item = u32>,
    len: usize,
) -> Result<(), PackageError> {
    if let Some(position) = unique(kind, values)?.last().filter(|p| **p as usize >= len) {
        return Err(PackageError::Invalid(kind, position.to_string()));
    }
    Ok(())
}
