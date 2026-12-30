//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind necessary equality terms to the same physical keys used by row publication.

use super::{ColumnDef, PhysicalIndexDefinitions, Value, ValueIndexKey, BTREE, HASH};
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
                && !index.uses_comparator()
                && (branches || unique_tuple);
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
            // A necessary equality bounds every disjunct. Keep the normal
            // intersection for unrelated independent column indexes.
            if key.is_none() && !branches {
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
