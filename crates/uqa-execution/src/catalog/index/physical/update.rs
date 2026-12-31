//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain index entries only when every indexed input keeps its stored representation.

use super::{column_value, PhysicalIndexDefinitions};
use uqa_sql::{
    ast::{Expr, IndexKey},
    catalog::index::EnforcedKey,
};
use uqa_storage::document_store::Document;

enum Input<'a> {
    Field(&'a str),
    Expression(&'a Expr),
}

fn input_keys<'a>(
    keys: &'a [IndexKey],
    predicate: Option<&'a Expr>,
) -> impl Iterator<Item = Input<'a>> {
    keys.iter()
        .map(|key| match key {
            IndexKey::Column(name) => Input::Field(name),
            IndexKey::Expression(expression) => Input::Expression(expression),
        })
        .chain(predicate.map(Input::Expression))
}

impl PhysicalIndexDefinitions {
    fn update_inputs<'a>(
        &'a self,
        table: &'a str,
        enforced: &'a [EnforcedKey],
    ) -> impl Iterator<Item = Input<'a>> {
        let constraints = enforced
            .iter()
            .flat_map(|key| input_keys(&key.keys, key.predicate.as_deref()));
        let indexes = self
            .indexes
            .values()
            .filter(move |index| index.table == table)
            .flat_map(|index| {
                input_keys(&index.keys, index.definition.predicate.as_deref()).chain(
                    index
                        .definition
                        .included_columns
                        .iter()
                        .map(|name| Input::Field(name)),
                )
            });
        constraints.chain(indexes)
    }

    /// A direct heap patch does not keep a second copy of the source row.
    /// Compare only selected fields for ordinary keys. A predicate or
    /// expression can depend on the entire row, so use the full comparison once.
    pub(crate) fn stored_inputs_unchanged(
        &self,
        table: &str,
        enforced: &[EnforcedKey],
        document: &Document,
        field_changed: impl Fn(&str, &uqa_core::Value) -> Result<bool, uqa_sql::SQLError>,
        compare_row: impl FnOnce(&dyn Fn(&Document) -> bool) -> Result<bool, uqa_sql::SQLError>,
    ) -> Result<bool, uqa_sql::SQLError> {
        for input in self.update_inputs(table, enforced) {
            let Input::Field(field) = input else {
                return compare_row(&|previous| {
                    self.inputs_unchanged(table, enforced, previous, document)
                });
            };
            if field_changed(field, column_value(document, field))? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn inputs_unchanged(
        &self,
        table: &str,
        enforced: &[EnforcedKey],
        previous: &Document,
        document: &Document,
    ) -> bool {
        let changed = |column: &str| {
            !column_value(previous, column).has_same_representation(column_value(document, column))
        };
        let row_changed = || {
            previous
                .keys()
                .chain(document.keys())
                .any(|column| changed(column))
        };
        let expression_changed = |expression: &Expr| {
            expression.any_node(&|node| match node {
                Expr::Column(column) | Expr::QualifiedColumn { column, .. } => {
                    if !previous.contains_key(column.as_str())
                        && !document.contains_key(column.as_str())
                    {
                        row_changed()
                    } else {
                        changed(column)
                    }
                }
                Expr::Star
                | Expr::QualifiedStar(_)
                | Expr::InternalColumn(_)
                | Expr::Position(_) => row_changed(),
                _ => false,
            })
        };
        !self
            .update_inputs(table, enforced)
            .any(|input| match input {
                Input::Field(column) => changed(column),
                Input::Expression(expression) => expression_changed(expression),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::index::physical::PreparedIndex;
    use std::collections::BTreeMap;
    use uqa_core::Value;
    use uqa_sql::catalog::index::IndexDefinition;

    #[test]
    fn legacy_vector_index_retention_observes_expression_predicate_and_included_inputs() {
        let definitions = PhysicalIndexDefinitions {
            indexes: BTreeMap::from([(
                ("t".into(), "key".into()),
                PreparedIndex {
                    name: "key".into(),
                    table: "t".into(),
                    method: Some(uqa_sql::catalog::access_methods::BTREE.oid),
                    btree_fill: Some(uqa_sql::schema::indexes::options::BTreeFillFactor::default()),
                    keys: vec![IndexKey::Expression(Box::new(Expr::Column(
                        "expression_input".into(),
                    )))],
                    definition: IndexDefinition {
                        included_columns: vec!["included".into()],
                        predicate: Some(Box::new(Expr::Column("predicate_input".into()))),
                        ..IndexDefinition::default()
                    },
                },
            )]),
        };
        let previous = Document::from([
            ("expression_input".into(), Value::Float(0.0)),
            ("predicate_input".into(), Value::Bool(true)),
            ("included".into(), Value::Int(1)),
            ("unindexed".into(), Value::Int(1)),
        ]);
        assert!(definitions.inputs_unchanged("t", &[], &previous, &previous));
        for (column, value) in [
            ("expression_input", Value::Float(-0.0)),
            ("predicate_input", Value::Bool(false)),
            ("included", Value::Int(2)),
            ("unindexed", Value::Int(2)),
        ] {
            let mut current = previous.clone();
            current.insert(column.into(), value);
            assert_eq!(
                definitions.inputs_unchanged("t", &[], &previous, &current),
                column == "unindexed"
            );
            assert!(definitions.inputs_unchanged("other", &[], &previous, &current));
        }
    }
}
