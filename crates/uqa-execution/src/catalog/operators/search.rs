//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apply namespace visibility once per signature before any type coercion.

use super::{projection, CatalogReadView};
use crate::catalog::{namespaces, RelationNameResolution};
use uqa_core::memory::{BudgetedMap, Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    catalog::{
        operators::{
            declared::{OperatorArguments, OperatorSearch, StoredOperator},
            OPERATORS,
        },
        temporary_namespace::is_temporary_schema_name,
        VirtualRelation,
    },
    SQLError,
};

impl CatalogReadView {
    /// Unqualified lookup needs to inspect declared overloads only when
    /// the database or a namespace on the path contributes signatures.
    pub fn has_operator_candidates(&self, path: &[String]) -> bool {
        !self.snapshot().definitions.operators.is_empty()
            || path
                .iter()
                .any(|schema| schema == uqa_sql::catalog::AG_CATALOG_SCHEMA)
    }

    pub fn operator_candidates(
        &self,
        input: OperatorSearch<'_>,
        resolution: &RelationNameResolution,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<StoredOperator>>, SQLError> {
        let ordinary;
        let memory = if let Some(budget) = control.budget() {
            budget
        } else {
            ordinary = uqa_core::memory::MemoryBudget::new(usize::MAX);
            &ordinary
        };
        let mut selected: BudgetedMap<OperatorArguments, (usize, StoredOperator)> =
            BudgetedMap::new(memory);
        let mut path = None;
        let namespace = VirtualRelation::PgOperator.namespace();
        let qualified = input
            .schema
            .map(|schema| projection::schema_object_oid(self, schema));
        for row in self.operator_catalog().declarations() {
            control.check()?;
            if !input.matches(row) {
                continue;
            }
            let oid = i64::from(row.namespace.get());
            let rank = if let Some(required) = qualified {
                if required != oid {
                    continue;
                }
                0
            } else {
                if path.is_none() {
                    path = Some(namespaces::current_schema_names_with_control(
                        self,
                        resolution,
                        &resolution.current_user,
                        true,
                        control,
                    )?);
                }
                let path = path.as_deref().expect("resolved path");
                let mut index = None;
                for (position, schema) in path.iter().enumerate() {
                    control.check()?;
                    if !is_temporary_schema_name(schema)
                        && projection::schema_object_oid(self, schema) == oid
                    {
                        index = Some(position);
                        break;
                    }
                    if schema == namespace
                        && OPERATORS.iter().any(|builtin| {
                            builtin.name == input.name && row.arguments.matches(builtin)
                        })
                    {
                        break;
                    }
                }
                let Some(position) = index else { continue };
                position
            };
            if selected
                .get(&row.arguments)
                .is_none_or(|(earlier, _)| rank < *earlier)
            {
                selected.insert(row.arguments, (rank, *row))?;
            }
        }
        let mut result = ProductionVec::new(*control);
        for (_, (_, row)) in selected.iter() {
            result.push_produced(control.finish(*row, control.empty_reservation())?)?;
        }
        result.finish().map_err(Into::into)
    }
}
