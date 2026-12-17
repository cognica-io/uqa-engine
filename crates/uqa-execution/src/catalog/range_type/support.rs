//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Invoke a pinned range definition's selected SQL comparison and exact-key owners.

use parking_lot::Mutex;
use std::{collections::BTreeMap, sync::Arc};
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};
use uqa_sql::{
    ast::ExpressionPseudoType,
    catalog::{
        collations::CollationSelection,
        index::{operator_classes::BTreeComparator, operator_families::slots},
        range_type::StoredRange,
    },
    expr::{enums::EnumComparisonState, SQLValueCatalog},
    SQLError,
};

use crate::catalog::CatalogReadView;

/// A session retains one private subtype support call per range type. Immutable catalog readers do not own these states; rollback does not reset a previously selected enum comparison type.
#[derive(Default)]
pub struct RangeComparisonStates {
    states: Mutex<BTreeMap<u32, Arc<EnumComparisonState>>>,
}

impl RangeComparisonStates {
    fn get(&self, range_oid: u32) -> Arc<EnumComparisonState> {
        Arc::clone(self.states.lock().entry(range_oid).or_default())
    }
}

/// Compare admitted endpoints without input, domain validation or canonicalization. Both range and multirange identities select the same definition and private support state.
pub fn compare_bounds(
    view: &CatalogReadView,
    values: &dyn SQLValueCatalog,
    states: Option<&RangeComparisonStates>,
    range_oid: u32,
    bounds: (&Value, &Value),
    control: &ProductionControl<'_>,
) -> Result<std::cmp::Ordering, SQLError> {
    control.check()?;
    let definition = definition(view, range_oid)?;
    compare_definition_bounds(definition, values, states, bounds, control)
}

/// Compare an already borrowed definition without constructing a catalog-wide OID index.
pub(crate) fn compare_definition_bounds(
    definition: &StoredRange,
    values: &dyn SQLValueCatalog,
    states: Option<&RangeComparisonStates>,
    bounds: (&Value, &Value),
    control: &ProductionControl<'_>,
) -> Result<std::cmp::Ordering, SQLError> {
    control.check()?;
    let selected = match comparison(definition, values, control)? {
        BTreeComparator::Builtin(class) => {
            class.bind_input(&definition.subtype, class.name, control)?
        }
        BTreeComparator::Procedure(binding) => {
            let (mut binding, _memory) = binding.into_parts();
            binding.input_collation = CollationSelection::from_oid(definition.collation_oid);
            return values.invoke_btree_comparator(&binding, bounds, control);
        }
        BTreeComparator::Missing { family, input } => return Err(missing(family, input)),
    };
    let state = (ExpressionPseudoType::from_oid(selected.class().input_type_oid)
        == Some(ExpressionPseudoType::AnyEnum))
    .then(|| states.map(|states| states.get(definition.oid)))
    .flatten();
    uqa_sql::expr::compare_btree_inputs_with_invocation_state(
        selected,
        bounds.0,
        bounds.1,
        definition.collation_oid,
        Some(values),
        state.as_deref(),
        control,
    )
}

/// Encode a finite bound under the range's selected subtype class and collation.
pub fn bound_equality_key(
    view: &CatalogReadView,
    values: &dyn SQLValueCatalog,
    range_oid: u32,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<u8>>, SQLError> {
    control.check()?;
    let definition = definition(view, range_oid)?;
    let selected = match comparison(definition, values, control)? {
        BTreeComparator::Builtin(class) => {
            class.bind_input(&definition.subtype, class.name, control)?
        }
        BTreeComparator::Procedure(_) => {
            return Err(SQLError::Internal(
                "range comparison has no exact key".into(),
            ))
        }
        BTreeComparator::Missing { family, input } => return Err(missing(family, input)),
    };
    crate::distinct::btree_input_key_with_collation_and_control(
        selected,
        value,
        definition.collation_oid,
        Some(values),
        control,
    )
}

fn definition(view: &CatalogReadView, oid: u32) -> Result<&StoredRange, SQLError> {
    view.range_definition_by_oid(oid)?
        .ok_or_else(|| SQLError::Internal(format!("cache lookup failed for range type {oid}")))
}

fn comparison(
    definition: &StoredRange,
    values: &dyn SQLValueCatalog,
    control: &ProductionControl<'_>,
) -> Result<BTreeComparator, SQLError> {
    BTreeComparator::select(definition.subtype_operator_class, Some(values), control)
}

fn missing(family: u32, input: u32) -> SQLError {
    SQLError::Internal(format!(
        "missing support function {}({input},{input}) in opfamily {family}",
        slots::COMPARISON
    ))
}
