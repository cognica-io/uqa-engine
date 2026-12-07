//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A relation alias preserves the child's physical row while admitting its replacement namespace and ordering.

use super::{ColumnSelection, PhysicalOperator};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::SQLError;

#[derive(Clone, Copy)]
enum OutputPositions {
    Physical,
    Logical,
}

#[derive(Clone, Copy)]
enum ProjectionColumns<'a> {
    Scan,
    Source(Option<&'a [String]>),
}

impl<'a> ColumnSelection<'a> {
    pub(crate) fn dropping_internal_with_control(
        child: Box<dyn PhysicalOperator + 'a>,
        columns: &[uqa_sql::ast::InternalColumnRef],
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let (child, schema) = crate::physical::construction::OperatorBuild::run(child, |child| {
            crate::RowSchema::without_internal_attributes_with_control(
                child.row_schema(),
                columns,
                control,
            )
        })?;
        Self::with_same_layout(child, schema, control)
    }

    pub(crate) fn with_analyzed_records(
        child: Box<dyn PhysicalOperator + 'a>,
        analyzed: &crate::RowSchema,
        control: &ProductionControl<'_>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        crate::physical::construction::OperatorBuild::build(child, |owner| {
            let schema = owner
                .row_schema()
                .with_record_fields_from_with_control(analyzed, control)?;
            if !schema.shares_index(owner.row_schema()) {
                owner.attach(|child| {
                    Ok(Box::new(Self::with_same_layout(child, schema, control)?))
                })?;
            }
            Ok(())
        })
    }

    fn with_same_layout(
        child: Box<dyn PhysicalOperator + 'a>,
        schema: crate::RowSchema,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let (child, (ordering, memory)) =
            crate::physical::construction::OperatorBuild::run(child, |child| {
                let mut ordering = ProductionVec::new(*control);
                for order in child.output_ordering() {
                    ordering.push_produced(
                        control.finish(order.clone(), control.empty_reservation())?,
                    )?;
                }
                let (ordering, memory) = ordering.finish()?.into_parts();
                Ok((
                    ordering,
                    control.combine(memory, control.reserve(size_of::<Self>())?),
                ))
            })?;
        Ok(Self {
            child,
            schema,
            ordering,
            rebind_lock_qualifier: None,
            discard_lock_origins: false,
            _memory: memory,
            compact_slots: None,
        })
    }

    pub(crate) fn with_physical_output<'s>(
        child: Box<dyn PhysicalOperator + 'a>,
        columns: impl Iterator<Item = (&'s str, usize)> + Clone,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::with_output_positions(child, columns, OutputPositions::Physical, control)
    }

    pub(crate) fn with_logical_output<'s>(
        child: Box<dyn PhysicalOperator + 'a>,
        columns: impl Iterator<Item = (&'s str, usize)> + Clone,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::with_output_positions(child, columns, OutputPositions::Logical, control)
    }

    fn with_output_positions<'s>(
        child: Box<dyn PhysicalOperator + 'a>,
        columns: impl Iterator<Item = (&'s str, usize)> + Clone,
        kind: OutputPositions,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let (child, (schema, ordering, memory)) =
            crate::physical::construction::OperatorBuild::run(child, |owner| {
                let mut positions = ProductionVec::new(*control);
                for (_, slot) in columns.clone() {
                    control.check()?;
                    let position = match kind {
                        OutputPositions::Logical => Some(slot),
                        OutputPositions::Physical => (0..owner.row_schema().len())
                            .find(|index| owner.row_schema().physical_slot(*index) == Some(slot)),
                    };
                    positions.push_copy(position)?;
                }
                let (ordering, memory) = super::remap_ordering_with_control(
                    owner.output_ordering(),
                    &positions,
                    control,
                )?
                .into_parts();
                let schema = match kind {
                    OutputPositions::Physical => {
                        crate::RowSchema::with_physical_output_with_control(
                            owner.row_schema(),
                            columns,
                            control,
                        )
                    }
                    OutputPositions::Logical => crate::RowSchema::with_logical_output_with_control(
                        owner.row_schema(),
                        None,
                        columns,
                        control,
                    ),
                }?;
                Ok((
                    schema,
                    ordering,
                    control.combine(memory, control.reserve(size_of::<Self>())?),
                ))
            })?;
        Ok(Self {
            child,
            schema,
            ordering,
            rebind_lock_qualifier: None,
            discard_lock_origins: false,
            _memory: memory,
            compact_slots: None,
        })
    }

    pub(crate) fn with_scan_projection_with_control(
        child: Box<dyn PhysicalOperator + 'a>,
        qualifier: &str,
        aliases: &[String],
        wanted: Option<&uqa_sql::plan::source_projection::SourceProjection>,
        rebind_locks: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        Self::project_columns(
            child,
            ProjectionColumns::Scan,
            qualifier,
            aliases,
            wanted,
            rebind_locks,
            control,
        )
    }

    pub(crate) fn with_source_projection_with_control(
        child: Box<dyn PhysicalOperator + 'a>,
        source_columns: Option<&[String]>,
        qualifier: &str,
        aliases: &[String],
        wanted: Option<&uqa_sql::plan::source_projection::SourceProjection>,
        rebind_locks: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        Self::project_columns(
            child,
            ProjectionColumns::Source(source_columns),
            qualifier,
            aliases,
            wanted,
            rebind_locks,
            control,
        )
    }

    fn project_columns(
        child: Box<dyn PhysicalOperator + 'a>,
        columns: ProjectionColumns<'_>,
        qualifier: &str,
        aliases: &[String],
        wanted: Option<&uqa_sql::plan::source_projection::SourceProjection>,
        rebind_locks: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        crate::physical::construction::OperatorBuild::build(child, |owner| {
            let layout = Self::prepare_columns(
                &**owner,
                columns,
                qualifier,
                aliases,
                wanted,
                rebind_locks,
                control,
            )?;
            owner.wrap(|child| layout.attach(child));
            Ok(())
        })
    }

    pub(crate) fn prepare_source_projection(
        child: &dyn PhysicalOperator,
        qualifier: &str,
        aliases: &[String],
        wanted: Option<&uqa_sql::plan::source_projection::SourceProjection>,
        rebind_locks: bool,
        control: &ProductionControl<'_>,
    ) -> Result<PreparedProjection, SQLError> {
        Self::prepare_columns(
            child,
            ProjectionColumns::Source(None),
            qualifier,
            aliases,
            wanted,
            rebind_locks,
            control,
        )
    }

    fn prepare_columns(
        child: &dyn PhysicalOperator,
        columns: ProjectionColumns<'_>,
        qualifier: &str,
        aliases: &[String],
        wanted: Option<&uqa_sql::plan::source_projection::SourceProjection>,
        rebind_locks: bool,
        control: &ProductionControl<'_>,
    ) -> Result<PreparedProjection, SQLError> {
        let mut selected = ProductionVec::new(*control);
        let declared = match columns {
            ProjectionColumns::Source(Some(names)) => names,
            _ => child.row_schema().columns(),
        };
        for (position, fallback) in declared.iter().enumerate() {
            control.check()?;
            let name = aliases.get(position).map_or_else(
                || child.row_schema().public_name(position).unwrap_or(fallback),
                String::as_str,
            );
            if wanted.is_none_or(|wanted| wanted.contains(name)) {
                selected.push_copy((name, position))?;
            }
        }
        let schema = match columns {
            ProjectionColumns::Scan => crate::RowSchema::with_scan_projection_with_control(
                child.row_schema(),
                qualifier,
                selected.iter().copied(),
                control,
            ),
            ProjectionColumns::Source(_) => crate::RowSchema::with_qualified_source_with_control(
                child.row_schema(),
                qualifier,
                selected.iter().copied(),
                control,
            ),
        }?;
        let mut ordering = ProductionVec::new(*control);
        for order in child.output_ordering() {
            let Some(position) = selected
                .iter()
                .position(|(_, input)| *input == order.position)
            else {
                break;
            };
            ordering.push_produced(control.finish(
                crate::PhysicalOrder {
                    position,
                    ..order.clone()
                },
                control.empty_reservation(),
            )?)?;
        }
        let rebind_lock_qualifier = (rebind_locks && !qualifier.is_empty())
            .then(|| crate::RowLockName::copy_with_control(qualifier, control))
            .transpose()?;
        let (ordering, memory) = ordering.finish()?.into_parts();
        let memory = control.combine(memory, control.reserve(size_of::<Self>())?);
        let layout = PreparedProjection {
            schema,
            ordering,
            rebind_lock_qualifier,
            discard_lock_origins: matches!(columns, ProjectionColumns::Source(_)) && !rebind_locks,
            compact_slots: None,
            memory,
        };
        match columns {
            ProjectionColumns::Scan => Ok(layout),
            ProjectionColumns::Source(_) => layout.in_relation_namespace(control),
        }
    }

    pub(crate) fn with_join_alias_with_control(
        child: Box<dyn PhysicalOperator + 'a>,
        alias: &str,
        columns: &[String],
        control: &ProductionControl<'_>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        crate::physical::construction::OperatorBuild::build(child, |owner| {
            let schema = uqa_sql::semantics::alias_join_physical_schema_with_control(
                owner.row_schema(),
                alias,
                columns,
                control,
            )?;
            let mut ordering = ProductionVec::new(*control);
            for order in owner.output_ordering() {
                control.check()?;
                if order.position >= schema.len() {
                    break;
                }
                ordering
                    .push_produced(control.finish(order.clone(), control.empty_reservation())?)?;
            }
            let (ordering, ordering_memory) = ordering.finish()?.into_parts();
            let layout = PreparedProjection {
                schema,
                ordering,
                rebind_lock_qualifier: None,
                discard_lock_origins: false,
                compact_slots: None,
                memory: control.combine(ordering_memory, control.reserve(size_of::<Self>())?),
            }
            .in_relation_namespace(control)?;
            owner.wrap(|child| layout.attach(child));
            Ok(())
        })
    }
}

type RelationProjection = (crate::RowSchema, Option<Produced<Vec<Option<usize>>>>);

/// Physical slots encode a relation's attribute order for qualified wildcards and whole-row values. A fresh namespace must establish that order before another JOIN can hide any of its attributes.
pub(super) fn relation_namespace(
    schema: crate::RowSchema,
    control: &ProductionControl<'_>,
) -> Result<RelationProjection, SQLError> {
    if schema
        .layout_slots()
        .iter()
        .enumerate()
        .all(|(position, slot)| position == *slot)
    {
        control.check()?;
        return Ok((schema, None));
    }
    let width = schema.physical_width();
    let (schema, sources) = schema.canonical_relation_projection_with_control(control)?;
    let mut slots = ProductionVec::new(*control);
    for source in &*sources {
        slots.push_copy((*source < width).then_some(*source))?;
    }
    Ok((schema, Some(slots.finish()?)))
}

pub(crate) struct PreparedProjection {
    schema: crate::RowSchema,
    ordering: Vec<crate::PhysicalOrder>,
    rebind_lock_qualifier: Option<crate::RowLockName>,
    discard_lock_origins: bool,
    compact_slots: Option<Vec<Option<usize>>>,
    memory: Option<uqa_core::memory::MemoryReservation>,
}

impl PreparedProjection {
    fn in_relation_namespace(mut self, control: &ProductionControl<'_>) -> Result<Self, SQLError> {
        let (schema, slots) = relation_namespace(self.schema, control)?;
        self.schema = schema;
        if let Some(slots) = slots {
            let (slots, memory) = slots.into_parts();
            self.compact_slots = Some(slots);
            self.memory = control.combine(self.memory, memory);
        }
        Ok(self)
    }

    pub(crate) fn attach<'a>(
        self,
        child: Box<dyn PhysicalOperator + 'a>,
    ) -> Box<dyn PhysicalOperator + 'a> {
        Box::new(ColumnSelection {
            child,
            schema: self.schema,
            ordering: self.ordering,
            rebind_lock_qualifier: self.rebind_lock_qualifier,
            discard_lock_origins: self.discard_lock_origins,
            compact_slots: self.compact_slots,
            _memory: self.memory,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::{memory::MemoryBudget, CancellationToken};

    #[test]
    fn scan_projection_admits_public_aliases_and_retains_the_last_schema_reader() {
        let schema = crate::RowSchema::with_column_metadata(
            Some("original"),
            [
                ("x".into(), Some(uqa_sql::ColumnType::Text), Some(950)),
                ("n".into(), Some(uqa_sql::ColumnType::Integer), None),
            ],
        );
        let aliases = vec!["a".repeat(4 << 20), "number".into()];
        let memory = MemoryBudget::new(64 << 20);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let control = ProductionControl::new(&memory, &original, &invoking);
        let build = || {
            ColumnSelection::with_scan_projection_with_control(
                Box::new(crate::TableScan::from_physical_rows(
                    schema.clone(),
                    Vec::new(),
                )),
                "q",
                &aliases,
                None,
                true,
                &control,
            )
        };
        let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
        let mut result = None;
        let allocations = allocation_counter::measure(|| result = Some(build()));
        assert_eq!(result.unwrap().err().unwrap().sqlstate(), Some("53200"));
        assert!(allocations.bytes_total < 256 << 10, "{allocations:?}");
        assert_eq!(memory.used(), occupied.bytes());
        drop(occupied);
        for token in [&original, &invoking] {
            token.cancel();
            assert_eq!(build().err().unwrap().sqlstate(), Some("57014"));
            assert_eq!(memory.used(), 0);
            token.reset();
        }
        let mut operator = build().unwrap();
        let retained = operator.row_schema().clone();
        assert_eq!(retained.columns(), aliases);
        assert_eq!(retained.qualified_slot("q", &aliases[0]), Some(0));
        assert_eq!(retained.qualified_slot("q", "number"), Some(1));
        assert_eq!(retained.column_collation(0), Some(950));
        assert!(memory.used() >= aliases[0].len());
        operator.close().unwrap();
        drop(operator);
        assert!(memory.used() >= aliases[0].len());
        drop(retained);
        assert_eq!(memory.used(), 0);
    }
}
