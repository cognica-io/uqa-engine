//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::catalog::CatalogReadView;
use uqa_core::{catalog_acl::RelationTupleLocations, TupleLocation};
use uqa_sql::{
    ast::ColumnDef,
    catalog::{
        relation_attributes::{column_by_number, DroppedAttribute},
        VirtualRelation,
    },
    SQLError,
};

impl CatalogReadView {
    /// Resolve a locking scan's logical key to the stored version visible in its catalog generation.
    pub fn projected_tuple_location(
        &self,
        catalog: VirtualRelation,
        row: u64,
    ) -> Result<Option<TupleLocation>, SQLError> {
        let (oid, number) = match catalog {
            VirtualRelation::PgNamespace => return Ok(self.namespace_tuple_location(row)),
            VirtualRelation::PgClass => {
                let Ok(oid) = u32::try_from(row) else {
                    return Ok(None);
                };
                (oid, None)
            }
            VirtualRelation::PgAttribute => {
                let Some((oid, number)) = crate::row_locks::shared_objects::attribute_row_key(row)
                else {
                    return Ok(None);
                };
                (oid, Some(number))
            }
            _ => return Ok(None),
        };
        let snapshot = self.snapshot();
        if let Some(bootstrap) = uqa_sql::catalog::BootstrapRelationTuple::for_oid(i64::from(oid)) {
            return Ok(
                bootstrap.visible_location(number, &snapshot.definitions.system_relation_security)
            );
        }
        let Some(identity) =
            crate::catalog::projection::relation_identity_for_oid(self, i64::from(oid))?
        else {
            return Ok(None);
        };
        if let Some(table) = snapshot.tables.get(&identity) {
            return Ok(attribute_location(
                &table.security.tuple_locations,
                &table.columns,
                &table.dropped_attributes,
                number,
            ));
        }
        let definitions = &snapshot.definitions;
        if let Some(view) = definitions.views.get(&identity) {
            let locations = &view.security.tuple_locations;
            return Ok(match number {
                None => locations.relation,
                Some(number) => usize::try_from(i32::from(number) - 1)
                    .ok()
                    .and_then(|index| view.output_columns.as_ref()?.get(index))
                    .and_then(|name| locations.columns.get(name).copied()),
            });
        }
        if let Some(table) = definitions.foreign_tables.get(&identity) {
            if let Some(security) = definitions.foreign_table_security.get(&identity) {
                return Ok(attribute_location(
                    &security.tuple_locations,
                    &table.columns,
                    &table.dropped_attributes,
                    number,
                ));
            }
        }
        Ok(None)
    }
}

fn attribute_location(
    locations: &RelationTupleLocations,
    columns: &[ColumnDef],
    dropped: &[DroppedAttribute],
    number: Option<i16>,
) -> Option<TupleLocation> {
    let Some(number) = number else {
        return locations.relation;
    };
    if let Some(column) = column_by_number(columns, i64::from(number)) {
        return locations.columns.get(&column.name).copied();
    }
    let slot = dropped.iter().find(|slot| slot.number == number)?;
    locations.columns.get(&slot.name()).copied()
}
