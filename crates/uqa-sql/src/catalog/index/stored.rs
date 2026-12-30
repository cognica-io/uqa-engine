//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode stored index metadata and inspect column references in key, included-column, then predicate order.
use super::IndexDefinition;
use crate::{
    ast::{CreateIndex, IndexKey},
    schema::dependencies::schema_expr_references_column,
};

pub mod input;

/// Index parameters are a JSON object on disk. Preserve declaration order
/// for reloptions and index definitions, including through a rebuild.
pub fn encode_parameters(options: &[(String, String)]) -> Result<String, serde_json::Error> {
    struct Parameters<'a>(&'a [(String, String)]);
    impl serde::Serialize for Parameters<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.collect_map(self.0.iter().map(|(key, value)| (key, value)))
        }
    }
    serde_json::to_string(&Parameters(options))
}

pub fn parameters(text: &str) -> Result<Vec<(String, String)>, crate::SQLError> {
    use serde::Deserializer;
    struct Parameters;
    impl<'de> serde::de::Visitor<'de> for Parameters {
        type Value = Vec<(String, String)>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("stored index parameters")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut entries: A,
        ) -> Result<Self::Value, A::Error> {
            let mut params = Vec::new();
            while let Some(pair) = entries.next_entry()? {
                params.push(pair);
            }
            Ok(params)
        }
    }
    let mut reader = serde_json::Deserializer::from_str(text);
    reader
        .deserialize_map(Parameters)
        .and_then(|options| reader.end().map(|()| options))
        .map_err(|error| crate::SQLError::Internal(format!("stored index parameters: {error}")))
}

/// Restore the complete SQL declaration for validation or a physical rebuild without changing its durable catalog identity.
pub fn declaration(
    row: &uqa_core::catalog_index::CatalogIndexRow,
) -> Result<CreateIndex, crate::SQLError> {
    let mut definition = index_definition(row.definition_json.as_deref())?;
    let columns = IndexKey::read_stored_uncontrolled(&row.columns_json)?;
    declaration_from_parts(row, &mut definition, columns)
}

/// Rebuild from already decoded catalog attributes, including the selected class of each key.
pub fn declaration_from_parts(
    row: &uqa_core::catalog_index::CatalogIndexRow,
    definition: &mut IndexDefinition,
    columns: Vec<IndexKey>,
) -> Result<CreateIndex, crate::SQLError> {
    Ok(CreateIndex {
        mode: crate::ast::IndexBuildMode::Ordinary,
        key_collations: Vec::new(),
        key_operator_classes: Vec::new(),
        attribute_names: std::mem::take(&mut definition.key_names),
        name: Some(row.relation.name.clone()),
        table: row.table_name.clone(),
        access_method: row.index_type.clone(),
        columns,
        included_columns: std::mem::take(&mut definition.included_columns),
        column_order: std::mem::take(&mut definition.column_order),
        predicate: std::mem::take(&mut definition.predicate),
        unique: definition.unique,
        nulls_not_distinct: definition.nulls_not_distinct,
        if_not_exists: false,
        options: parameters(&row.parameters_json)?,
        option_namespaces: Vec::new(),
    })
}
pub fn index_definition(definition: Option<&str>) -> Result<IndexDefinition, crate::SQLError> {
    input::definition_uncontrolled(definition)
}

/// Observe an index's durable address without decoding predicates, key types or included-column payloads. Full definition validation remains at catalog restoration and publication.
pub fn catalog_object_identity(
    definition: Option<&str>,
) -> Result<Option<uqa_core::catalog_identity::CatalogObjectIdentity>, serde_json::Error> {
    #[derive(serde::Deserialize)]
    struct Definition {
        catalog: Option<Identity>,
    }
    #[derive(serde::Deserialize)]
    struct Identity {
        identity: uqa_core::catalog_identity::CatalogObjectIdentity,
    }
    definition.map_or(Ok(None), |text| {
        serde_json::from_str::<Definition>(text)
            .map(|definition| definition.catalog.map(|catalog| catalog.identity))
    })
}
pub fn references_column(
    keys: &str,
    definition: Option<&str>,
    column: &str,
) -> Result<bool, crate::SQLError> {
    let keys = IndexKey::read_stored_uncontrolled(keys)?;
    Ok(index_definition(definition)?.references_column(&keys, column))
}

impl IndexDefinition {
    pub fn references_column(&self, keys: &[IndexKey], column: &str) -> bool {
        keys.iter()
            .any(|key| schema_expr_references_column(&key.expression(), column))
            || self.included_columns.iter().any(|name| name == column)
            || self
                .predicate
                .as_deref()
                .is_some_and(|expr| schema_expr_references_column(expr, column))
    }
}

/// Preserve catalog identities and displayed key names while rebinding column references.
pub fn rename_column_references(
    keys: &mut [IndexKey],
    definition: &mut IndexDefinition,
    from: &str,
    to: &str,
) -> Result<(), String> {
    use crate::schema::dependencies::rewrites::rename_schema_expr_column;
    if let std::borrow::Cow::Owned(names) = definition.attribute_names(keys) {
        definition.key_names = names;
    }
    for key in keys {
        match key {
            IndexKey::Column(name) => {
                if name == from {
                    *name = to.into();
                }
            }
            IndexKey::Expression(expression) => {
                rename_schema_expr_column(expression, from, to)?;
            }
        }
    }
    for column in &mut definition.included_columns {
        if column == from {
            *column = to.into();
        }
    }
    if let Some(predicate) = definition.predicate.as_deref_mut() {
        rename_schema_expr_column(predicate, from, to)?;
    }
    Ok(())
}

/// Retain the indexed relation's whole-row bindings through a table rename.
pub fn rename_relation_references(
    keys: &mut [IndexKey],
    definition: &mut IndexDefinition,
    from: &uqa_core::RelationIdentity,
    to: &str,
) -> Result<(), String> {
    use crate::schema::dependencies::rewrites::rename_schema_expr_relation;
    for key in keys {
        if let IndexKey::Expression(expression) = key {
            rename_schema_expr_relation(expression, from, to)?;
        }
    }
    if let Some(predicate) = definition.predicate.as_deref_mut() {
        rename_schema_expr_relation(predicate, from, to)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
