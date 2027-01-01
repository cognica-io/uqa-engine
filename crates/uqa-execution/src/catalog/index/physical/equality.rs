//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind necessary equality terms to the same physical keys used by row publication.

use super::{ColumnDef, IndexKey, PhysicalIndexDefinitions, Value, ValueIndexKey, BTREE, HASH};
use uqa_core::memory::ProductionControl;
use uqa_core::{catalog_identity::CatalogObjectIdentity, Predicate};
use uqa_operators::OperatorTree;
use uqa_sql::{catalog::index::lookup::EqualityDomain, expr::SQLValueCatalog, SQLError};

/// Native comparison terms have the storage domain of their source column.
/// A catalog operator can only use a family declaring that exact strategy.
#[derive(Clone, Copy)]
pub enum EqualityTerms<'a> {
    Native(&'a [OperatorTree]),
    Bound {
        operator: u32,
        field: &'a str,
        value: &'a Value,
    },
}

/// Bound tuple or hash code. A user procedure runs only when the executor
/// actually visits the index, never while costing a candidate.
pub enum EqualityKey {
    Stored(Predicate),
    HashProcedure(u32),
}

/// A physical equality key and the logical column range covering its hits. The complete SQL predicate is always rechecked.
pub struct EqualityProbe {
    pub owner: CatalogObjectIdentity,
    pub unique: bool,
    pub field: String,
    pub predicate: Predicate,
    pub physical: Option<(ValueIndexKey, EqualityKey)>,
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
        (field == name && domain.accepts(value)).then_some(value)
    })
}

/// A range after a contiguous equality prefix belongs to that prefix.
/// Column postings for the range alone would visit every other prefix.
fn range_after_equality(
    suffix: &[IndexKey],
    terms: &[OperatorTree],
    columns: &[ColumnDef],
) -> bool {
    for key in suffix {
        let Some(name) = key.column() else {
            break;
        };
        if terms.iter().any(|term| matches!(
            term,
            OperatorTree::Filter { field, predicate, source: None }
                if field == name && crate::catalog::index::value::ordered_interval(predicate).is_some()
        )) {
            return true;
        }
        if equality(terms, columns, name).is_none() {
            break;
        }
    }
    false
}

impl PhysicalIndexDefinitions {
    /// Inspect only direct conjuncts. An equality inside a union cannot restrict its siblings. A complete unique tuple takes priority even when *each* individual posting list is large.
    pub fn equality_probe(
        &self,
        table: &str,
        table_id: [u8; 16],
        columns: &[ColumnDef],
        input: EqualityTerms<'_>,
        catalog: &dyn SQLValueCatalog,
        control: &ProductionControl<'_>,
    ) -> Result<Option<EqualityProbe>, SQLError> {
        let terms = match input {
            EqualityTerms::Native(terms) => terms,
            EqualityTerms::Bound { .. } => &[],
        };
        let branches = terms
            .iter()
            .any(|term| matches!(term, OperatorTree::Union(_)));
        let mut selected = None;
        for binding in self.local_indexes(table) {
            let index = binding.index;
            let Some(owner) = index.scan_owner(table_id) else {
                continue;
            };
            let Some(field) = index.keys.first().and_then(|key| key.column()) else {
                continue;
            };
            let hash = index.method == Some(HASH.oid);
            let unique_tuple = index.definition.unique && index.keys.len() > 1;
            let btree = index.method == Some(BTREE.oid)
                && (branches || index.keys.len() > 1)
                && !index.uses_comparator();
            if !(hash || btree) {
                continue;
            }
            let leading = match input {
                EqualityTerms::Bound {
                    field: name, value, ..
                } if hash && name == field => value,
                EqualityTerms::Bound { .. } => continue,
                EqualityTerms::Native(terms) => {
                    let Some(value) = equality(terms, columns, field) else {
                        continue;
                    };
                    value
                }
            };
            let key = if hash {
                if index
                    .definition
                    .column_order
                    .first()
                    .is_some_and(|order| order.overrides_collation)
                {
                    continue;
                }
                let support = index.hash_support(Some(catalog))?;
                match input {
                    EqualityTerms::Native(_) if !support.equality => continue,
                    EqualityTerms::Bound { operator, .. } if support.operator != Some(operator) => {
                        continue
                    }
                    _ => {}
                }
                Some(match support.procedure {
                    Some(oid) => EqualityKey::HashProcedure(oid),
                    None => EqualityKey::Stored(Predicate::Equals(index.bucket(
                        support,
                        leading,
                        None,
                        Some(catalog),
                        control,
                    )?)),
                })
            } else if unique_tuple && index.collations(columns).is_empty() {
                index
                    .keys
                    .iter()
                    .map(|key| equality(terms, columns, key.column()?).cloned())
                    .collect::<Option<Vec<_>>>()
                    .map(|values| EqualityKey::Stored(Predicate::Equals(Value::Row(values.into()))))
            } else {
                None
            };
            // A necessary equality bounds every disjunct and every later
            // range on the same key. Keep independent index intersections.
            if key.is_none() && !branches && !range_after_equality(&index.keys[1..], terms, columns)
            {
                continue;
            }
            let unique = index.definition.unique && (key.is_some() || index.keys.len() == 1);
            let rank = (!unique, index.keys.len(), owner.oid);
            if selected.as_ref().is_some_and(|(best, _)| *best <= rank) {
                continue;
            }
            selected = Some((
                rank,
                EqualityProbe {
                    owner,
                    unique,
                    field: field.to_owned(),
                    predicate: Predicate::Equals(leading.clone()),
                    physical: key.map(|value| (ValueIndexKey::Index(binding.key.clone()), value)),
                },
            ));
        }
        Ok(selected.map(|(_, probe)| probe))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_must_follow_a_contiguous_equality_prefix_on_the_same_key() {
        let keys = [
            IndexKey::Column("group_id".into()),
            IndexKey::Column("position".into()),
        ];
        let columns = ["group_id", "position"]
            .map(|name| ColumnDef::nullable(name, uqa_sql::ColumnType::Integer));
        let term = |field: &str, predicate| OperatorTree::Filter {
            field: field.into(),
            predicate,
            source: None,
        };
        let group = || term("group_id", Predicate::Equals(Value::Int(2)));
        let range = || term("position", Predicate::GreaterThan(Value::Int(3)));
        assert!(range_after_equality(&keys, &[range(), group()], &columns));
        assert!(!range_after_equality(&keys, &[range()], &columns));
        assert!(!range_after_equality(
            &keys,
            &[
                group(),
                term("unrelated", Predicate::LessThan(Value::Int(4)))
            ],
            &columns
        ));
        assert!(!range_after_equality(
            &keys,
            &[group(), OperatorTree::Union(vec![range(), group()])],
            &columns
        ));
        assert!(!range_after_equality(
            &keys,
            &[group(), term("position", Predicate::LessThan(Value::Null))],
            &columns
        ));
    }
}
