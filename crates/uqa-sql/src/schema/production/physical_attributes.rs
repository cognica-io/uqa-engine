//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical scan metadata owns its executor attributes and hidden SQL aliases.

use super::{copy, optional_type};
use crate::{
    ast::InternalColumnRef,
    schema::{ColumnIdentity, RowSchema, SchemaMap},
    ColumnType, SQLError,
};
use uqa_core::memory::{ProductionControl, ProductionMap};

impl RowSchema {
    pub fn with_physical_identity_aliases_with_control<'a>(
        input: &'a Self,
        aliases: impl IntoIterator<Item = (Option<&'a str>, &'a str, usize, Option<&'a ColumnType>)>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut selected = ProductionMap::new(*control);
        let mut collations = crate::schema::collations::composition::Selection::new(
            &input.index.cold.collations,
            control,
        )?;
        for (qualifier, column, slot, ty) in aliases {
            assert!(
                slot < input.physical_width(),
                "physical identity alias is outside row width"
            );
            selected.insert_copy((qualifier, column), (slot, ty))?;
            collations.alias(
                (qualifier, column),
                input.inherited_physical_collation(slot),
                ty,
            )?;
        }
        let aliases = SchemaMap::from_produced(
            input
                .index
                .aliases
                .iter()
                .map(|(identity, slot)| {
                    Ok((
                        identity.clone_with_control(control)?,
                        control.finish(*slot, control.empty_reservation())?,
                    ))
                })
                .chain(selected.iter().map(|((qualifier, column), (slot, _))| {
                    Ok((
                        ColumnIdentity::from_parts_with_control(*qualifier, column, control)?,
                        control.finish(*slot, control.empty_reservation())?,
                    ))
                })),
            control,
        )?;
        let types = SchemaMap::from_produced(
            input
                .index
                .cold
                .aliases
                .iter()
                .map(|(identity, ty)| {
                    Ok((
                        identity.clone_with_control(control)?,
                        optional_type(ty.as_ref(), control)?,
                    ))
                })
                .chain(selected.iter().map(|((qualifier, column), (_, ty))| {
                    Ok((
                        ColumnIdentity::from_parts_with_control(*qualifier, column, control)?,
                        optional_type(*ty, control)?,
                    ))
                })),
            control,
        )?;
        let mut metadata = copy::metadata_with_identity_maps(
            input,
            collations.finish(control)?,
            aliases,
            types,
            control,
        )?;
        metadata.local_width = None;
        copy::with_metadata(input, metadata, control)
    }

    pub fn append_internal_typed_with_control<'a>(
        input: &'a Self,
        columns: impl IntoIterator<Item = (InternalColumnRef, Option<&'a ColumnType>)>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::append_internal_results(
            input,
            columns.into_iter().map(|(column, ty)| (column, ty, None)),
            control,
        )
    }

    /// Assign set-returning calls to physical slots with the declared tuple shape of their selected routine.
    pub fn append_internal_set_results_with_control<'a>(
        input: &Self,
        columns: impl IntoIterator<
            Item = (
                InternalColumnRef,
                &'a crate::semantics::sets::SetFunctionCall,
                Option<&'a ColumnType>,
            ),
        >,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::append_internal_results(
            input,
            columns.into_iter().map(|(column, call, ty)| {
                let output = if ty == Some(&ColumnType::Record) {
                    crate::semantics::FixedRecordOutput::for_call(&call.name, call.binding.as_ref())
                } else {
                    None
                };
                (column, ty, output)
            }),
            control,
        )
    }

    fn append_internal_results<'a>(
        input: &Self,
        columns: impl Iterator<
            Item = (
                InternalColumnRef,
                Option<&'a ColumnType>,
                Option<crate::semantics::FixedRecordOutput>,
            ),
        >,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut selected = ProductionMap::new(*control);
        let mut records = ProductionMap::new(*control);
        let mut collations = crate::schema::collations::composition::Selection::new(
            &input.index.cold.collations,
            control,
        )?;
        let base = input.physical_width();
        let mut width = base;
        for (column, ty, output) in columns {
            collations.internal(column, None, ty)?;
            selected.insert_copy(column, (width, ty))?;
            if let Some(output) = output {
                records.insert_copy(width, output)?;
            }
            width += 1;
        }
        let mut metadata = copy::metadata(input, control)?;
        metadata.collations = collations.finish(control)?;
        if !records.is_empty() {
            metadata.record_fields = SchemaMap::from_produced(
                metadata
                    .record_fields
                    .iter()
                    .map(|(slot, record)| {
                        Ok((
                            control.finish(*slot, control.empty_reservation())?,
                            control.finish(record.clone(), control.empty_reservation())?,
                        ))
                    })
                    .chain(records.iter().map(|(slot, output)| {
                        Ok((
                            control.finish(*slot, control.empty_reservation())?,
                            control
                                .finish(output.metadata(control)?, control.empty_reservation())?,
                        ))
                    })),
                control,
            )?;
        }
        metadata.internal = SchemaMap::from_produced(
            input
                .index
                .executor_attributes
                .iter()
                .map(|(column, slot)| {
                    Ok((
                        control.finish(*column, control.empty_reservation())?,
                        control.finish(*slot, control.empty_reservation())?,
                    ))
                })
                .chain(selected.iter().map(|(column, (slot, _))| {
                    Ok((
                        control.finish(*column, control.empty_reservation())?,
                        control.finish(*slot, control.empty_reservation())?,
                    ))
                })),
            control,
        )?;
        metadata.internal_types = SchemaMap::from_produced(
            input
                .index
                .cold
                .executor_attribute_types
                .iter()
                .map(|(column, ty)| {
                    Ok((
                        control.finish(*column, control.empty_reservation())?,
                        optional_type(ty.as_ref(), control)?,
                    ))
                })
                .chain(selected.iter().map(|(column, (_, ty))| {
                    Ok((
                        control.finish(*column, control.empty_reservation())?,
                        optional_type(*ty, control)?,
                    ))
                })),
            control,
        )?;
        metadata.local_width = None;
        copy::with_metadata_width(input, metadata, width, control)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::{memory::MemoryBudget, CancellationToken};

    #[test]
    fn set_result_slots_own_declared_record_fields_until_the_last_schema_is_released() {
        use crate::semantics::sets::SetFunctionCall;

        let relation = crate::ast::InternalRelationId::allocate();
        let call = SetFunctionCall {
            placeholder: relation.column(1),
            name: "pg_catalog.pg_get_wait_events".into(),
            binding: None,
            args: Vec::new(),
            level: 0,
        };
        let input = RowSchema::with_qualified_types(
            "q",
            vec!["existing".into()],
            vec![Some(ColumnType::Integer)],
        );
        let column = relation.column(7);
        let build = |control: &ProductionControl<'_>| {
            RowSchema::append_internal_set_results_with_control(
                &input,
                [(column, &call, Some(&ColumnType::Record))],
                control,
            )
        };
        let memory = MemoryBudget::new(1 << 20);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let control = ProductionControl::new(&memory, &original, &invoking);
        let schema = build(&control).unwrap();
        assert_eq!(schema.columns(), input.columns());
        assert_eq!(schema.internal_slot(column), Some(1));
        assert_eq!(schema.internal_slot(call.placeholder), None);
        assert_eq!(
            schema.projection_input(&crate::ScalarExpr::InternalColumn(column)),
            Some(crate::schema::ProjectedSlot::BoundInput {
                physical: Some(1),
                collation: Some(0)
            })
        );
        let entry = schema
            .physical_record_metadata(1)
            .unwrap()
            .descriptor
            .as_ref()
            .unwrap()
            .clone();
        assert_eq!(entry.position("description"), Some(2));
        assert_eq!(entry.types[2], Some(ColumnType::Text));
        assert_eq!(entry.fields[2].collation_oid, 100);
        drop(schema);
        assert!(memory.used() > 0);
        drop(entry);
        assert_eq!(memory.used(), 0);

        let small = MemoryBudget::new(64);
        assert_eq!(
            build(&ProductionControl::new(&small, &original, &invoking))
                .unwrap_err()
                .sqlstate(),
            Some("53200")
        );
        assert_eq!(small.used(), 0);
        invoking.cancel();
        assert_eq!(build(&control).unwrap_err().sqlstate(), Some("57014"));
        assert_eq!(memory.used(), 0);
    }

    #[test]
    fn physical_scan_attributes_keep_slots_types_collations_and_alias_precedence() {
        let input = RowSchema::with_column_metadata(
            Some("q"),
            [
                ("x".into(), Some(ColumnType::Text), Some(950)),
                ("n".into(), Some(ColumnType::Integer), None),
            ],
        );
        let relation = crate::ast::InternalRelationId::allocate();
        let memory = MemoryBudget::new(1 << 20);
        let token = CancellationToken::new();
        let control = ProductionControl::new(&memory, &token, &token);
        let extended = RowSchema::append_internal_typed_with_control(
            &input,
            [
                (relation.column(0), Some(&ColumnType::BigInteger)),
                (relation.column(1), Some(&ColumnType::DoublePrecision)),
            ],
            &control,
        )
        .unwrap();
        assert_eq!(extended.columns(), input.columns());
        assert_eq!(extended.physical_width(), 4);
        assert_eq!(extended.internal_slot(relation.column(0)), Some(2));
        assert_eq!(extended.internal_slot(relation.column(1)), Some(3));
        assert_eq!(extended.column_collation(0), Some(950));
        let aliases = RowSchema::with_physical_identity_aliases_with_control(
            &extended,
            [
                (Some("q"), "hidden", 0, Some(&ColumnType::Text)),
                (Some("q"), "hidden", 3, Some(&ColumnType::DoublePrecision)),
                (Some("q"), "x", 2, Some(&ColumnType::BigInteger)),
                (Some("q"), "text_alias", 0, Some(&ColumnType::Text)),
            ],
            &control,
        )
        .unwrap();
        assert_eq!(aliases.qualified_slot("q", "hidden"), Some(3));
        assert_eq!(aliases.qualified_slot("q", "x"), Some(0));
        assert_eq!(
            aliases.qualified_type("q", "hidden"),
            Some(&ColumnType::DoublePrecision)
        );
        assert_eq!(
            aliases.qualified_type("q", "text_alias"),
            Some(&ColumnType::Text)
        );
        assert_eq!(aliases.internal_slot(relation.column(1)), Some(3));
        assert_eq!(aliases.columns(), input.columns());
        assert_eq!(input.physical_width(), 2);
        let retained = aliases.clone();
        drop(extended);
        let held = memory.used();
        drop(aliases);
        assert_eq!(memory.used(), held);
        drop(retained);
        assert_eq!(memory.used(), 0);
    }

    #[test]
    fn removing_hidden_attributes_only_admits_the_surviving_column_types() {
        let relation = crate::ast::InternalRelationId::allocate();
        let hidden = relation.column(0);
        let kept = relation.column(1);
        let public = RowSchema::with_column_metadata(
            Some("q"),
            [("x".into(), Some(ColumnType::Text), Some(950))],
        );
        let input = RowSchema::append_internal_typed(
            &public,
            &[
                (hidden, Some(ColumnType::Named("x".repeat(4 << 20)))),
                (kept, Some(ColumnType::Integer)),
            ],
        );
        let memory = MemoryBudget::new(64 << 10);
        let token = CancellationToken::new();
        let control = ProductionControl::new(&memory, &token, &token);
        let mut rejected = None;
        let allocations = allocation_counter::measure(|| {
            rejected = Some(RowSchema::without_internal_attributes_with_control(
                &input,
                &[kept],
                &control,
            ));
        });
        assert_eq!(rejected.unwrap().unwrap_err().sqlstate(), Some("53200"));
        assert!(allocations.bytes_total < 256 << 10, "{allocations:?}");
        assert_eq!(memory.used(), 0);

        let mut selected = None;
        let allocations = allocation_counter::measure(|| {
            selected = Some(RowSchema::without_internal_attributes_with_control(
                &input,
                &[hidden],
                &control,
            ));
        });
        assert!(allocations.bytes_total < 256 << 10, "{allocations:?}");
        let selected = selected.unwrap().unwrap();
        assert_eq!(selected.internal_slot(hidden), None);
        assert_eq!(selected.internal_type(hidden), None);
        assert_eq!(selected.internal_slot(kept), Some(2));
        assert_eq!(selected.internal_type(kept), Some(&ColumnType::Integer));
        assert_eq!(selected.qualified_slot("q", "x"), Some(0));
        assert_eq!(selected.column_collation(0), Some(950));
        assert_eq!(selected.physical_width(), input.physical_width());
        let reader = selected.clone();
        let held = memory.used();
        assert!(held > 0);
        drop(selected);
        assert_eq!(memory.used(), held);
        drop(reader);
        assert_eq!(memory.used(), 0);
    }

    #[test]
    fn physical_scan_aliases_admit_large_names_before_copying_and_release_failures() {
        let input = RowSchema::new(vec!["x".into()]);
        let name = "x".repeat(4 << 20);
        let memory = MemoryBudget::new(64 << 20);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let control = ProductionControl::new(&memory, &original, &invoking);
        let build = || {
            RowSchema::with_physical_identity_aliases_with_control(
                &input,
                [(Some("q"), name.as_str(), 0, Some(&ColumnType::Integer))],
                &control,
            )
        };
        let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
        let mut failed = None;
        let allocation = allocation_counter::measure(|| failed = Some(build()));
        assert_eq!(failed.unwrap().unwrap_err().sqlstate(), Some("53200"));
        assert!(allocation.bytes_total < 256 << 10, "{allocation:?}");
        assert_eq!(memory.used(), occupied.bytes());
        drop(occupied);
        for token in [&original, &invoking] {
            token.cancel();
            assert_eq!(build().unwrap_err().sqlstate(), Some("57014"));
            assert_eq!(memory.used(), 0);
            token.reset();
        }
        let schema = build().unwrap();
        assert_eq!(schema.qualified_slot("q", &name), Some(0));
        assert!(memory.used() >= name.len());
        drop(schema);
        assert_eq!(memory.used(), 0);
    }
}
