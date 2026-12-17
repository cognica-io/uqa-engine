//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A physical order is usable only with the same comparison semantics as
//! SQL's default B-tree family. Do not propagate a prefix past a column
//! whose custom class or collation is unavailable to this planner.
use super::{invalid, AccessPath, ModelPlanning, OperationEffect, ProductionVec, SQLError};
use uqa_core::memory::Produced;
use uqa_sql::catalog::{
    extensions::models::{FieldDomain, ModelOrder},
    index::operator_classes::default_btree_operator_class,
};

pub(super) fn derive(
    input: &ModelPlanning<'_>,
    path: &AccessPath,
) -> Result<Produced<Vec<ModelOrder>>, SQLError> {
    let OperationEffect::Scan { columns, .. } = &input.definition.operation.effect else {
        return Err(invalid("non-scan order"));
    };
    let mut prefix = ProductionVec::new(*input.control);
    for &key in &path.ordering {
        input.control.check()?;
        let column = columns
            .get(key.position as usize)
            .ok_or_else(|| invalid("order position outside result"))?;
        if matches!(column.domain, FieldDomain::Export(_)) {
            break;
        }
        let ty = column
            .domain
            .builtin_type()
            .ok_or_else(|| invalid("unbound order type"))?;
        if uqa_sql::schema::composites::type_is_collatable(&ty) {
            break;
        }
        let Some(class) = default_btree_operator_class(&ty) else {
            break;
        };
        prefix.push_copy(ModelOrder {
            key,
            nullable: column.nullable,
            family: class.family_oid,
        })?;
    }
    Ok(prefix.finish()?)
}
