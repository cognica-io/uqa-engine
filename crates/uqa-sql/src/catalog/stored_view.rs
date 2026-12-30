//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::security::BoundTableSecurity;
use std::ops::{Deref, DerefMut};
use uqa_core::{memory::OwnedMap, Value};

/// Evaluated view cells retain exact ordered field storage independently of public result maps.
pub type MaterializedViewRow = OwnedMap<String, Value>;

mod registry;
pub use registry::{CapturedViewDefinitions, ViewDefinitions};

/// One bound view query together with the fixed public column names captured when the view was created. `None` exists only while the catalog-opening migration reads formats written before column metadata was persisted.
#[derive(Debug, Clone)]
pub struct StoredView {
    /// Security is loaded independently from the durable catalog row.
    pub security: BoundTableSecurity,
    pub definition: StoredViewDefinition,
}

impl serde::Serialize for StoredView {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.definition.serialize(serializer)
    }
}

/// Query-definition JSON carries no authorization state. Restoration supplies validated security before publishing a view.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredViewDefinition {
    /// Stable logical relation identity. Renames and replacement preserve it; a zero value marks a legacy catalog row upgraded during initial open.
    #[serde(default)]
    pub object_id: [u8; 16],
    #[serde(deserialize_with = "restoration::deserialize_query")]
    pub query: crate::plan::QueryPlan,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_columns: Option<Vec<String>>,
    #[serde(default)]
    pub persistence: crate::ast::RelationPersistence,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<(String, String)>,
    #[serde(default)]
    pub kind: StoredViewKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub materialized_rows: Vec<MaterializedViewRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub materialized_column_types: Vec<Option<crate::ast::ColumnType>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub materialized_column_collations: Option<Vec<u32>>,
    #[serde(default = "default_view_populated")]
    pub populated: bool,
    /// The view's public OIDs, allocated when it was created; replacement keeps them. Views created before OIDs were recorded derive them from their identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_oids: Option<super::relation_oids::RelationCatalogOids>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_type_array_name: Option<String>,
}

impl StoredViewDefinition {
    /// Initial-open migration recovers missing collations from the stored query without changing its fixed column types or values.
    pub fn restore_materialized_collations(
        &mut self,
        query_schema: &crate::RowSchema,
    ) -> Result<(), crate::SQLError> {
        if self.materialized_column_collations.is_some() {
            return self.materialized_schema().map(|_| ());
        }
        if query_schema.column_types() != self.materialized_column_types {
            return Err(crate::SQLError::Internal("materialized view query types differ from its stored column types during migration".into()));
        }
        crate::schema::table_creation::create_table_as_columns(
            query_schema,
            self.output_columns.as_deref().unwrap_or_default(),
        )?;
        let collations = (0..query_schema.len())
            .map(|index| query_schema.column_collation(index).unwrap_or(0))
            .collect::<Vec<_>>();
        super::view::materialized_view_schema(
            self.output_columns.as_deref().unwrap_or_default(),
            &self.materialized_column_types,
            Some(&collations),
        )?;
        self.materialized_column_collations = Some(collations);
        Ok(())
    }

    pub fn materialized_schema(&self) -> Result<crate::RowSchema, crate::SQLError> {
        super::view::materialized_view_schema(
            self.output_columns.as_deref().unwrap_or_default(),
            &self.materialized_column_types,
            self.materialized_column_collations.as_deref(),
        )
    }

    /// The view's public OIDs: the recorded ones, or those its identity derives.
    #[must_use]
    pub fn relation_oids(&self) -> super::relation_oids::RelationCatalogOids {
        self.catalog_oids.unwrap_or_else(|| {
            super::relation_oids::RelationCatalogOids::legacy(
                super::relation_oids::RelationOidKind::View,
                &self.object_id,
            )
        })
    }
}

use super::view::StoredViewKind;

const fn default_view_populated() -> bool {
    true
}

impl Deref for StoredView {
    type Target = StoredViewDefinition;
    fn deref(&self) -> &Self::Target {
        &self.definition
    }
}

impl DerefMut for StoredView {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.definition
    }
}

impl StoredView {
    pub fn security(&self) -> BoundTableSecurity {
        self.security.clone()
    }

    pub fn set_security(&mut self, security: BoundTableSecurity) {
        self.security = security;
    }

    pub fn security_invoker(&self) -> bool {
        self.options.iter().any(|(name, value)| {
            name == "security_invoker" && matches!(value.as_str(), "true" | "on" | "yes" | "1")
        })
    }
}

impl StoredView {
    pub fn rewrite_definition(&self) -> crate::catalog::view::ViewRewriteDefinition {
        self.rewrite_with_query(self.query.clone())
    }

    /// Copy the editable query through the SQL plan constructor while the
    /// catalog retains ownership of security and materialized rows.
    pub fn try_rewrite_definition(
        &self,
    ) -> Result<crate::catalog::view::ViewRewriteDefinition, crate::SQLError> {
        Ok(self.rewrite_with_query(self.query.try_clone()?))
    }

    fn rewrite_with_query(
        &self,
        query: crate::plan::QueryPlan,
    ) -> crate::catalog::view::ViewRewriteDefinition {
        crate::catalog::view::ViewRewriteDefinition {
            query,
            output_columns: self.output_columns.clone(),
            options: self.options.clone(),
            kind: self.kind,
            materialized_column_types: self.materialized_column_types.clone(),
            materialized_column_collations: self.materialized_column_collations.clone(),
        }
    }
    pub fn row_schema(
        &self,
        routines: &dyn crate::routines::RoutineResolution,
        catalog: super::analysis::CatalogReadView,
        resolution: super::resolution::RelationNameResolution,
    ) -> Result<crate::RowSchema, crate::SQLError> {
        self.rewrite_definition_ref()
            .row_schema(routines, catalog, resolution)
    }
}

pub mod dependencies;

pub mod restoration;

pub mod references;
pub mod removal;
