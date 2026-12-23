//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Generated recursive names own static lookup metadata independently of visible row slots.

use crate::schema::columns::SystemAttribute;
use crate::schema::identity_lookup::ColumnKey;
use crate::{
    schema::{ColumnIdentity, RowSchema, SchemaMap, SchemaSet},
    ColumnType, SQLError,
};
use uqa_core::memory::{ProductionControl, ProductionMap};

impl RowSchema {
    pub(crate) fn add_conflicting_virtual_columns_with_control<'a>(
        self,
        fields: impl IntoIterator<Item = (&'a str, Option<&'a ColumnType>)>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut generated = ProductionMap::new(*control);
        for (name, ty) in fields {
            if generated.get(&name).is_none() {
                generated.insert_copy(name, ty)?;
            }
        }
        if generated.is_empty() {
            return Ok(self);
        }
        let binding_only = SchemaMap::from_produced(
            self.typed_virtual_identities()
                .map(|(identity, ty)| {
                    Ok((
                        identity.clone_with_control(control)?,
                        super::optional_type(ty, control)?,
                    ))
                })
                .chain(
                    generated
                        .iter()
                        .filter(|(name, _)| {
                            !self.index.cold.binding_only.keys().any(|identity| {
                                identity.qualifier().is_none() && identity.column() == **name
                            })
                        })
                        .map(|(name, ty)| {
                            Ok((
                                ColumnIdentity::from_parts_with_control(None, name, control)?,
                                super::optional_type(*ty, control)?,
                            ))
                        }),
                ),
            control,
        )?;
        let ambiguous = SchemaSet::from_produced(
            self.index
                .ambiguous_unqualified
                .iter()
                .map(|name| super::lease::boxed_text(name, control))
                .chain(
                    generated
                        .iter()
                        .filter(|(name, _)| {
                            self.index.unqualified.contains_key(**name)
                                || self
                                    .index
                                    .aliases
                                    .keys()
                                    .chain(self.index.cold.binding_only.keys())
                                    .any(|identity| {
                                        identity.qualifier().is_none()
                                            && identity.column() == **name
                                    })
                        })
                        .map(|(name, _)| super::lease::boxed_text(name, control)),
                ),
            control,
        )?;
        self.replace_virtual_names(binding_only, Some(ambiguous), control)
    }
}

impl RowSchema {
    /// Comma-separated entries and a JOIN condition expose both input namespaces. An explicit JOIN publishes its composite row, whose unnamed system attributes belong only to the qualified inputs.
    pub(crate) fn into_join_namespace_with_control(
        self,
        left: &Self,
        right: &Self,
        expose_inputs: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        control.check()?;
        let virtual_column = |schema: &Self, name: &str| {
            schema
                .index
                .cold
                .binding_only
                .contains_key(&(None, name) as &dyn ColumnKey)
        };
        if expose_inputs {
            let conflicts = SystemAttribute::ROW_ATTRIBUTES
                .into_iter()
                .filter(|attribute| {
                    let name = attribute.name();
                    (virtual_column(left, name)
                        && (right.has_unqualified_column(name) || left.column_is_ambiguous(name)))
                        || (virtual_column(right, name)
                            && (left.has_unqualified_column(name)
                                || right.column_is_ambiguous(name)))
                })
                .map(|attribute| (attribute.name(), Some(attribute.column_type())));
            return self.add_conflicting_virtual_columns_with_control(conflicts, control);
        }
        if !SystemAttribute::ROW_ATTRIBUTES
            .iter()
            .any(|attribute| virtual_column(&self, attribute.name()))
        {
            return Ok(self);
        }
        let binding_only = SchemaMap::from_produced(
            self.typed_virtual_identities()
                .filter(|(identity, _)| {
                    identity.qualifier().is_some()
                        || SystemAttribute::row_attribute(identity.column()).is_none()
                })
                .map(|(identity, ty)| {
                    Ok((
                        identity.clone_with_control(control)?,
                        super::optional_type(ty, control)?,
                    ))
                }),
            control,
        )?;
        self.replace_virtual_names(binding_only, None, control)
    }

    pub fn with_virtual_columns_with_control<'a>(
        input: &'a Self,
        columns: impl IntoIterator<Item = (Option<&'a str>, &'a str, Option<&'a ColumnType>)>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        input
            .clone()
            .add_virtual_columns_with_control(columns, control)
    }

    /// Add binding-only names to a finished layout. The virtual map owns its
    /// reservations separately and adds no physical columns or index entries.
    pub(crate) fn add_virtual_columns_with_control<'a>(
        self,
        columns: impl IntoIterator<Item = (Option<&'a str>, &'a str, Option<&'a ColumnType>)>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut selected = ProductionMap::new(*control);
        for (qualifier, column, ty) in columns {
            control.check()?;
            let exists = match qualifier {
                Some(range) => self.has_qualified_column(range, column),
                None => {
                    self.index.ambiguous_unqualified.contains(column)
                        || self.has_unqualified_column(column)
                }
            };
            if !exists && selected.get(&(qualifier, column)).is_none() {
                selected.insert_copy((qualifier, column), ty)?;
            }
        }
        if selected.is_empty() {
            return Ok(self);
        }
        let binding_only = SchemaMap::from_produced(
            self.typed_virtual_identities()
                .map(|(identity, ty)| {
                    Ok((
                        identity.clone_with_control(control)?,
                        super::optional_type(ty, control)?,
                    ))
                })
                .chain(selected.iter().map(|((qualifier, column), ty)| {
                    Ok((
                        ColumnIdentity::from_parts_with_control(*qualifier, column, control)?,
                        super::optional_type(*ty, control)?,
                    ))
                })),
            control,
        )?;
        self.replace_virtual_names(binding_only, None, control)
    }

    /// The virtual namespace and its ambiguity set own separate leases.
    /// Finish both before publishing them, keeping the physical index of a
    /// newly assembled schema and isolating readers of a shared generation.
    fn replace_virtual_names(
        mut self,
        binding_only: SchemaMap<ColumnIdentity, Option<ColumnType>>,
        ambiguous: Option<SchemaSet<Box<str>>>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        if let Some(index) = std::sync::Arc::get_mut(&mut self.index) {
            index.cold.binding_only = binding_only;
            if let Some(names) = ambiguous {
                index.ambiguous_unqualified = names;
            }
            control.check()?;
            return Ok(self);
        }
        let mut metadata =
            super::copy::metadata_with_virtual_columns(&self, binding_only, control)?;
        if let Some(names) = ambiguous {
            metadata.extra_ambiguous_unqualified = names;
        }
        super::copy::with_metadata(&self, metadata, control)
    }

    pub(crate) fn qualified_identity_type(&self, identity: &ColumnIdentity) -> Option<&ColumnType> {
        if self.index.ambiguous_qualified.contains(identity) {
            return None;
        }
        self.index
            .qualified
            .get(identity)
            .and_then(|position| self.column_type(*position))
            .or_else(|| {
                self.index
                    .cold
                    .aliases
                    .get(identity)
                    .and_then(Option::as_ref)
            })
            .or_else(|| {
                self.index
                    .cold
                    .binding_only
                    .get(identity)
                    .and_then(Option::as_ref)
            })
    }
}
