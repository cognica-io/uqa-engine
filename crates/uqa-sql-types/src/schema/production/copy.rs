//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Mutable binding transforms publish complete independent layout and lookup owners while sharing immutable descriptor generations.

use super::{
    lease::{boxed_text, SchemaMemory},
    optional_type,
};
use crate::{
    schema::{
        record_fields::RecordMetadata, ColumnIdentity, RowSchema, SchemaBuildMetadata, SchemaMap,
        SchemaSet, ScoreSource,
    },
    SQLError,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

#[derive(Default)]
struct LayoutChanges<'a> {
    removed: Option<&'a [crate::ast::InternalColumnRef]>,
    record_fields: Option<SchemaMap<usize, RecordMetadata>>,
    binding_only: Option<SchemaMap<ColumnIdentity, Option<crate::ColumnType>>>,
}

pub(super) fn metadata_with_virtual_columns(
    input: &RowSchema,
    binding_only: SchemaMap<ColumnIdentity, Option<crate::ColumnType>>,
    control: &ProductionControl<'_>,
) -> Result<SchemaBuildMetadata, SQLError> {
    layout_metadata(
        input,
        LayoutChanges {
            binding_only: Some(binding_only),
            ..LayoutChanges::default()
        },
        control,
    )
}

pub(in crate::schema) fn metadata(
    input: &RowSchema,
    control: &ProductionControl<'_>,
) -> Result<SchemaBuildMetadata, SQLError> {
    metadata_for_layout(input, None, None, control)
}

pub(in crate::schema) fn metadata_for_layout(
    input: &RowSchema,
    removed: Option<&[crate::ast::InternalColumnRef]>,
    record_fields: Option<SchemaMap<usize, RecordMetadata>>,
    control: &ProductionControl<'_>,
) -> Result<SchemaBuildMetadata, SQLError> {
    layout_metadata(
        input,
        LayoutChanges {
            removed,
            record_fields,
            ..LayoutChanges::default()
        },
        control,
    )
}

fn layout_metadata(
    input: &RowSchema,
    changes: LayoutChanges<'_>,
    control: &ProductionControl<'_>,
) -> Result<SchemaBuildMetadata, SQLError> {
    let aliases = SchemaMap::from_produced(
        input.index.aliases.iter().map(|(identity, slot)| {
            Ok((
                identity.clone_with_control(control)?,
                inline(*slot, control)?,
            ))
        }),
        control,
    )?;
    build_metadata(
        input,
        input.index.cold.collations.copy_with_control(control)?,
        aliases,
        identity_types(&input.index.cold.aliases, control)?,
        changes,
        control,
    )
}

pub(super) fn metadata_with_identity_maps(
    input: &RowSchema,
    collations: crate::schema::collations::Collations,
    aliases: SchemaMap<ColumnIdentity, usize>,
    alias_types: SchemaMap<ColumnIdentity, Option<crate::ColumnType>>,
    control: &ProductionControl<'_>,
) -> Result<SchemaBuildMetadata, SQLError> {
    build_metadata(
        input,
        collations,
        aliases,
        alias_types,
        LayoutChanges::default(),
        control,
    )
}

fn build_metadata(
    input: &RowSchema,
    collations: crate::schema::collations::Collations,
    aliases: SchemaMap<ColumnIdentity, usize>,
    alias_types: SchemaMap<ColumnIdentity, Option<crate::ColumnType>>,
    changes: LayoutChanges<'_>,
    control: &ProductionControl<'_>,
) -> Result<SchemaBuildMetadata, SQLError> {
    control.check()?;
    let LayoutChanges {
        removed,
        record_fields,
        binding_only,
    } = changes;
    let index = &input.index;
    let cold = &index.cold;
    let retains = |column: &crate::ast::InternalColumnRef| {
        removed.is_none_or(|keys| keys.binary_search(column).is_err())
    };
    let scores_or_presence = |column: crate::ast::InternalColumnRef| {
        removed.is_none() || (retains(&column) && index.executor_attributes.contains_key(&column))
    };
    let score_sources = selected_scores(input, scores_or_presence, control)?;
    let mut output = SchemaBuildMetadata {
        collations,
        row_types: cold.row_types.clone(),
        row_presence: if removed.is_some() {
            cold.row_presence
                .retaining_with_control(scores_or_presence, control)?
        } else {
            cold.row_presence.clone()
        },
        record_fields: match record_fields {
            Some(fields) => fields,
            None => SchemaMap::from_produced(
                cold.record_fields.iter().map(|(slot, record)| {
                    Ok((inline(*slot, control)?, inline(record.clone(), control)?))
                }),
                control,
            )?,
        },
        aliases,
        alias_types,
        internal: SchemaMap::from_produced(
            index
                .executor_attributes
                .iter()
                .filter(|(column, _)| retains(column))
                .map(|(identity, slot)| Ok((inline(*identity, control)?, inline(*slot, control)?))),
            control,
        )?,
        internal_types: SchemaMap::from_produced(
            cold.executor_attribute_types
                .iter()
                .filter(|(column, _)| retains(column))
                .map(|(identity, ty)| {
                    Ok((
                        inline(*identity, control)?,
                        optional_type(ty.as_ref(), control)?,
                    ))
                }),
            control,
        )?,
        wildcard_hidden: wildcard_hidden(input, control)?,
        binding_only: match binding_only {
            Some(fields) => fields,
            None => identity_types(&cold.binding_only, control)?,
        },
        open_qualifiers: SchemaSet::from_produced(
            cold.open_qualifiers
                .iter()
                .map(|name| optional_text(name.as_deref(), control)),
            control,
        )?,
        ..SchemaBuildMetadata::empty_with_control(control)
    };
    if removed.is_none() {
        output.extra_ambiguous_unqualified = SchemaSet::from_produced(
            index
                .ambiguous_unqualified
                .iter()
                .map(|name| boxed_text(name, control)),
            control,
        )?;
        output.extra_ambiguous_qualified = SchemaSet::from_produced(
            index
                .ambiguous_qualified
                .iter()
                .map(|identity| identity.clone_with_control(control).map_err(Into::into)),
            control,
        )?;
        output.local_width = cold.local_width;
        output
            .lateral_restrictions
            .clone_from(&cold.lateral_restrictions);
    }
    let (score_sources, memory) = score_sources.into_parts();
    output.score_sources = score_sources;
    output.memory = SchemaMemory::new(memory);
    Ok(output)
}

pub(super) fn wildcard_hidden(
    input: &RowSchema,
    control: &ProductionControl<'_>,
) -> Result<SchemaSet<usize>, SQLError> {
    SchemaSet::from_produced(
        input
            .index
            .cold
            .wildcard_hidden
            .iter()
            .map(|position| inline(*position, control)),
        control,
    )
}

pub(super) fn score_sources(
    input: &RowSchema,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<ScoreSource>>, SQLError> {
    selected_scores(input, |_| true, control)
}

fn selected_scores(
    input: &RowSchema,
    keep: impl Fn(crate::ast::InternalColumnRef) -> bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<ScoreSource>>, SQLError> {
    let mut scores = ProductionVec::new(*control);
    for source in &input.index.cold.score_sources {
        control.check()?;
        if !keep(source.column) {
            continue;
        }
        let qualifier = optional_text(source.qualifier.as_deref(), control)?;
        let (qualifier, memory) = qualifier.into_parts();
        scores.push_produced(control.finish(
            ScoreSource {
                qualifier,
                column: source.column,
            },
            memory,
        )?)?;
    }
    Ok(scores.finish()?)
}

fn identity_types(
    input: &SchemaMap<ColumnIdentity, Option<crate::ColumnType>>,
    control: &ProductionControl<'_>,
) -> Result<SchemaMap<ColumnIdentity, Option<crate::ColumnType>>, SQLError> {
    SchemaMap::from_produced(
        input.iter().map(|(identity, ty)| {
            Ok((
                identity.clone_with_control(control)?,
                optional_type(ty.as_ref(), control)?,
            ))
        }),
        control,
    )
}

fn inline<T>(value: T, control: &ProductionControl<'_>) -> Result<Produced<T>, SQLError> {
    Ok(control.finish(value, control.empty_reservation())?)
}

pub(in crate::schema) fn optional_text(
    value: Option<&str>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Option<Box<str>>>, SQLError> {
    let (value, memory) = match value {
        Some(value) => {
            let (value, memory) = boxed_text(value, control)?.into_parts();
            (Some(value), memory)
        }
        None => (None, control.empty_reservation()),
    };
    Ok(control.finish(value, memory)?)
}

pub(in crate::schema) fn with_metadata(
    input: &RowSchema,
    metadata: SchemaBuildMetadata,
    control: &ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    with_metadata_width(input, metadata, input.physical_width(), control)
}

pub(super) fn with_metadata_width(
    input: &RowSchema,
    metadata: SchemaBuildMetadata,
    width: usize,
    control: &ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    let mut columns = ProductionVec::new(*control);
    let mut identities = ProductionVec::new(*control);
    let mut types = ProductionVec::new(*control);
    let mut slots = ProductionVec::new(*control);
    for (position, name) in input.columns().iter().enumerate() {
        columns.push_produced(control.copy_text(name)?)?;
        identities.push_produced(input.identities()[position].clone_with_control(control)?)?;
        types.push_produced(optional_type(input.column_type(position), control)?)?;
        slots.push_copy(input.index.slots[position])?;
    }
    super::parts::produce(
        columns.finish()?,
        identities.finish()?,
        types.finish()?,
        slots.finish()?,
        width,
        metadata,
        control,
    )
}
