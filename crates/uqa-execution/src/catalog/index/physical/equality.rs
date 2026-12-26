//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind necessary equality terms to the same physical keys used by row publication.

use super::{ColumnDef, PhysicalIndexDefinitions, Value, ValueIndexKey, BTREE};
use uqa_core::{catalog_identity::CatalogObjectIdentity, Predicate};
use uqa_operators::OperatorTree;
use uqa_sql::catalog::index::lookup::EqualityDomain;

/// A complete unique tuple or its leading column. The complete SQL predicate is always rechecked.
pub struct EqualityProbe {
    pub owner: CatalogObjectIdentity,
    pub unique: bool,
    pub field: String,
    pub predicate: Predicate,
    pub tuple: Option<(ValueIndexKey, Predicate)>,
}

fn equality<'a>(terms: &'a [OperatorTree], columns: &[ColumnDef], name: &str) -> Option<&'a Value> {
    let column = columns.iter().find(|column| column.name == name)?;
    let domain = EqualityDomain::of(&column.ty, column.collation_oid)?;
    terms.iter().find_map(|term| {
        let OperatorTree::Filter {
            field,
            predicate: Predicate::Equals(value),
            source: None,
        } = term
        else {
            return None;
        };
        (field == name
            && matches!(
                (domain, value),
                (EqualityDomain::Integer, Value::Int(_))
                    | (EqualityDomain::Text, Value::Str(_))
                    | (EqualityDomain::Boolean, Value::Bool(_))
                    | (EqualityDomain::Bytes, Value::Bytes(_))
            ))
        .then_some(value)
    })
}

impl PhysicalIndexDefinitions {
    /// Inspect only direct conjuncts. An equality inside a union cannot restrict its siblings. A complete unique tuple takes priority even when *each* individual posting list is large.
    pub fn equality_probe(
        &self,
        table: &str,
        table_id: [u8; 16],
        columns: &[ColumnDef],
        terms: &[OperatorTree],
    ) -> Option<EqualityProbe> {
        let branches = terms
            .iter()
            .any(|term| matches!(term, OperatorTree::Union(_)));
        self.local_indexes(table)
            .filter_map(|binding| {
                let index = binding.index;
                let owner = index.scan_owner(table_id)?;
                if index.method != Some(BTREE.oid) || index.uses_comparator() {
                    return None;
                }
                let field = index.keys.first()?.column()?;
                let leading = equality(terms, columns, field)?;
                let tuple = if index.definition.unique
                    && index.keys.len() > 1
                    && index.collations(columns).is_empty()
                {
                    let values = index
                        .keys
                        .iter()
                        .map(|key| equality(terms, columns, key.column()?).cloned())
                        .collect::<Option<Vec<_>>>();
                    values.map(|values| {
                        (
                            ValueIndexKey::Index(binding.key.clone()),
                            Predicate::Equals(Value::Row(values.into())),
                        )
                    })
                } else {
                    None
                };
                // A single necessary equality bounds all disjuncts without reading or costing their table-wide ranges. Keep the normal intersection for unrelated independent indexes.
                if tuple.is_none() && !branches {
                    return None;
                }
                let unique = tuple.is_some() || (index.definition.unique && index.keys.len() == 1);
                let rank = (!unique, index.keys.len(), owner.oid);
                Some((
                    rank,
                    EqualityProbe {
                        owner,
                        unique,
                        field: field.to_owned(),
                        predicate: Predicate::Equals(leading.clone()),
                        tuple,
                    },
                ))
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, probe)| probe)
    }
}
