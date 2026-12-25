//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Correlated outer-scope schema composition.

use std::collections::{HashMap, HashSet};

use crate::ast::ColumnType;

use super::{ColumnIdentity, RowSchema, SchemaBuildMetadata, SchemaSet, NULL_SLOT};

#[cfg(test)]
mod tests;

impl RowSchema {
    /// Overlay a statically typed correlated outer scope. The outer columns remain hidden from schema iteration and star expansion, but both qualified and unqualified lookup aliases retain their declared SQL types for expression binding.
    pub fn with_typed_outer_scope(
        input: &Self,
        outer_columns: &[(String, Option<ColumnType>)],
    ) -> Self {
        let identities = outer_columns
            .iter()
            .map(|(column, ty)| (ColumnIdentity::unqualified(column), ty.clone()))
            .collect::<Vec<_>>();
        Self::with_typed_outer_identities(input, &identities)
    }

    /// Overlay a correlated outer scope carried as structured identities.
    pub fn with_typed_outer_identities(
        input: &Self,
        outer_columns: &[(ColumnIdentity, Option<ColumnType>)],
    ) -> Self {
        let outer_base = input.physical_width();
        let current_qualifiers = input.relation_qualifiers().collect::<HashSet<_>>();
        let mut current_unqualified = input
            .identities()
            .iter()
            .map(ColumnIdentity::column)
            .collect::<HashSet<_>>();
        current_unqualified.extend(
            input
                .index
                .aliases
                .keys()
                .filter(|identity| identity.qualifier().is_none())
                .map(ColumnIdentity::column),
        );

        let mut aliases = input.index.aliases.clone();
        let mut alias_types = input.index.cold.aliases.clone();
        let mut ambiguous_qualified = input.index.ambiguous_qualified.clone();
        let mut outer_exact = HashSet::<&str>::new();
        let mut outer_qualified = HashMap::<&str, Vec<usize>>::new();
        let mut outer_qualified_counts = HashMap::<ColumnIdentity, usize>::new();
        for (identity, _) in outer_columns {
            if identity
                .qualifier()
                .is_some_and(|qualifier| !current_qualifiers.contains(qualifier))
            {
                *outer_qualified_counts.entry(identity.clone()).or_default() += 1;
            }
        }
        for (position, (identity, ty)) in outer_columns.iter().enumerate() {
            let slot = outer_base + position;
            if let Some(qualifier) = identity.qualifier() {
                if !current_qualifiers.contains(qualifier) {
                    if outer_qualified_counts.get(identity) == Some(&1) {
                        aliases.insert(identity.clone(), slot);
                        alias_types.insert(identity.clone(), ty.clone());
                    } else {
                        aliases.remove(identity);
                        alias_types.remove(identity);
                        ambiguous_qualified.insert(identity.clone());
                    }
                }
                outer_qualified
                    .entry(identity.column())
                    .or_default()
                    .push(position);
            } else {
                outer_exact.insert(identity.column());
                if !current_unqualified.contains(identity.column()) {
                    aliases.insert(identity.clone(), slot);
                    alias_types.insert(identity.clone(), ty.clone());
                }
            }
        }

        let mut outer_ambiguous = SchemaSet::default();
        for (column, positions) in outer_qualified {
            if current_unqualified.contains(column) || outer_exact.contains(column) {
                continue;
            }
            match positions.as_slice() {
                [position] => {
                    let identity = ColumnIdentity::unqualified(column);
                    aliases.insert(identity.clone(), outer_base + position);
                    alias_types.insert(identity, outer_columns[*position].1.clone());
                }
                [_, _, ..] => {
                    outer_ambiguous.insert(Box::<str>::from(column));
                }
                [] => {}
            }
        }

        Self::from_typed_parts_with_aliases_and_exact_precedence(
            input.columns().to_vec(),
            input.identities().to_vec(),
            input.column_types().to_vec(),
            input.index.slots.to_vec(),
            input.physical_width() + outer_columns.len(),
            SchemaBuildMetadata {
                collations: input.index.cold.collations.clone(),
                record_fields: input.index.cold.record_fields.clone(),
                aliases,
                alias_types,
                internal: input.index.executor_attributes.clone(),
                internal_types: input.index.cold.executor_attribute_types.clone(),
                score_sources: input.index.cold.score_sources.clone(),
                wildcard_hidden: input.index.cold.wildcard_hidden.clone(),
                binding_only: input.index.cold.binding_only.clone(),
                row_types: input.index.cold.row_types.clone(),
                row_presence: input.index.cold.row_presence.clone(),
                lateral_restrictions: input.index.cold.lateral_restrictions.clone(),
                open_qualifiers: input.index.cold.open_qualifiers.clone(),
                extra_ambiguous_unqualified: outer_ambiguous,
                extra_ambiguous_qualified: ambiguous_qualified,
                ..SchemaBuildMetadata::default()
            },
        )
    }

    /// Further outer scopes must preserve the original boundary between
    /// local slots and correlated references.
    pub(super) fn local_physical_width(&self) -> usize {
        self.index
            .cold
            .local_width
            .unwrap_or_else(|| self.physical_width())
    }

    /// Overlay an existing positional outer scope while preserving its complete structured lookup layout and sharing its physical value fragments.
    #[expect(
        clippy::too_many_lines,
        reason = "outer-scope merge keeps schema and value precedence aligned"
    )]
    pub fn with_outer_schema(input: &Self, outer: &Self) -> Self {
        let mut collations = input.index.cold.collations.clone();
        let outer_base = input.physical_width();
        let current_qualifiers = input.relation_qualifiers().collect::<HashSet<_>>();
        let mut current_unqualified = input
            .index
            .unqualified
            .keys()
            .map(std::convert::AsRef::as_ref)
            .collect::<HashSet<_>>();
        current_unqualified.extend(
            input
                .index
                .aliases
                .keys()
                .filter(|identity| identity.qualifier().is_none())
                .map(ColumnIdentity::column),
        );

        let shifted_slot = |slot: usize| {
            if slot == NULL_SLOT {
                NULL_SLOT
            } else {
                outer_base + slot
            }
        };
        let mut aliases = input.index.aliases.clone();
        let mut alias_types = input.index.cold.aliases.clone();
        let mut ambiguous_unqualified = input.index.ambiguous_unqualified.clone();
        let mut ambiguous_qualified = input.index.ambiguous_qualified.clone();

        let qualified_identities = outer
            .index
            .qualified
            .keys()
            .chain(
                outer
                    .index
                    .aliases
                    .keys()
                    .filter(|identity| identity.qualifier().is_some()),
            )
            .chain(outer.index.ambiguous_qualified.iter())
            .cloned()
            .collect::<HashSet<_>>();
        for identity in qualified_identities {
            let qualifier = identity
                .qualifier()
                .expect("qualified outer identity has a qualifier");
            if current_qualifiers.contains(qualifier) {
                continue;
            }
            if outer.qualified_column_is_ambiguous(qualifier, identity.column()) {
                aliases.remove(&identity);
                alias_types.remove(&identity);
                ambiguous_qualified.insert(identity);
                continue;
            }
            let slot = outer
                .qualified_slot(qualifier, identity.column())
                .map_or(NULL_SLOT, shifted_slot);
            let ty = outer.qualified_type(qualifier, identity.column()).cloned();
            collations.alias(
                &identity,
                outer.qualified_collation(qualifier, identity.column()),
                ty.as_ref(),
            );
            aliases.insert(identity.clone(), slot);
            alias_types.insert(identity, ty);
        }

        let outer_unqualified = outer
            .index
            .unqualified
            .keys()
            .map(std::convert::AsRef::as_ref)
            .chain(
                outer
                    .index
                    .aliases
                    .keys()
                    .filter(|identity| identity.qualifier().is_none())
                    .map(ColumnIdentity::column),
            )
            .chain(
                outer
                    .index
                    .ambiguous_unqualified
                    .iter()
                    .map(std::convert::AsRef::as_ref),
            )
            .collect::<HashSet<_>>();
        for column in outer_unqualified {
            if current_unqualified.contains(column) {
                continue;
            }
            let identity = ColumnIdentity::unqualified(column);
            if outer.column_is_ambiguous(column) {
                aliases.remove(&identity);
                alias_types.remove(&identity);
                ambiguous_unqualified.insert(Box::<str>::from(column));
                continue;
            }
            let slot = outer.column_slot(column).map_or(NULL_SLOT, shifted_slot);
            aliases.insert(identity.clone(), slot);
            collations.alias(&identity, outer.collation_of(column), outer.type_of(column));
            alias_types.insert(identity, outer.type_of(column).cloned());
        }

        let mut internal = input.index.executor_attributes.clone();
        let mut internal_types = input.index.cold.executor_attribute_types.clone();
        for (column, slot) in &outer.index.executor_attributes {
            internal.insert(*column, shifted_slot(*slot));
        }
        for (column, ty) in &outer.index.cold.executor_attribute_types {
            collations.internal(*column, outer.internal_collation(*column), ty.as_ref());
            if let Some(existing) = internal_types.get(column) {
                assert_eq!(
                    existing, ty,
                    "structural identity type changed across correlated scopes"
                );
            } else {
                internal_types.insert(*column, ty.clone());
            }
        }
        let mut score_sources = input.index.cold.score_sources.clone();
        score_sources.extend(outer.index.cold.score_sources.iter().cloned());
        let mut open_qualifiers = input.index.cold.open_qualifiers.clone();
        open_qualifiers.extend(
            outer
                .index
                .cold
                .open_qualifiers
                .iter()
                .filter(|qualifier| {
                    qualifier
                        .as_deref()
                        .is_none_or(|qualifier| !input.has_qualifier(qualifier))
                })
                .cloned(),
        );

        let schema = Self::from_typed_parts_with_aliases_and_exact_precedence(
            input.columns().to_vec(),
            input.identities().to_vec(),
            input.column_types().to_vec(),
            input.index.slots.to_vec(),
            input.physical_width() + outer.physical_width(),
            SchemaBuildMetadata {
                collations,
                record_fields: Self::joined_record_fields(input, outer, input.physical_width()),
                aliases,
                alias_types,
                internal,
                internal_types,
                score_sources,
                wildcard_hidden: input.index.cold.wildcard_hidden.clone(),
                binding_only: input.index.cold.binding_only.clone(),
                row_types: super::relation_types::RelationRowTypes::with_outer(input, outer),
                row_presence: super::relation_presence::RelationPresence::with_outer(input, outer),
                lateral_restrictions: Self::outer_lateral_restrictions(input, outer),
                open_qualifiers,
                extra_ambiguous_unqualified: ambiguous_unqualified,
                extra_ambiguous_qualified: ambiguous_qualified,
                local_width: Some(input.local_physical_width()),
                ..SchemaBuildMetadata::default()
            },
        );
        let virtual_identities = outer
            .typed_virtual_identities()
            .filter(|(identity, _)| {
                identity
                    .qualifier()
                    .is_none_or(|qualifier| !current_qualifiers.contains(qualifier))
            })
            .map(|(identity, ty)| (identity.clone(), ty.cloned()))
            .collect::<Vec<_>>();
        let mut schema = Self::with_owned_virtual_identities(schema, &virtual_identities);
        let index = std::sync::Arc::make_mut(&mut schema.index);
        for (identity, _) in &virtual_identities {
            if input.index.cold.binding_only.contains_key(identity) {
                continue;
            }
            if let Some(ty) = index.cold.binding_only.get(identity) {
                index.cold.collations.virtual_column(
                    identity,
                    outer.virtual_collation(identity),
                    ty.as_ref(),
                );
            }
        }
        schema
    }
}
