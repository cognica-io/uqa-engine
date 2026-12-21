//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{CatalogReadView, RelationNameResolution};
use uqa_core::RelationIdentity;
use uqa_graph::{GraphLabelInfo, LabelKind};
use uqa_sql::catalog::AGEBaseType;
use uqa_sql::{ColumnType, SQLError};

/// One graph with its `ag_label` entries.
pub struct GraphCatalogEntry {
    pub name: String,
    pub labels: Vec<GraphLabelInfo>,
}

#[derive(Clone)]
pub struct AGELabelRelation {
    pub graph: String,
    pub label: GraphLabelInfo,
}

impl AGELabelRelation {
    pub fn canonical_name(&self) -> String {
        format!(
            "{}.{}",
            uqa_sql::expr::quote_ident(&self.graph),
            uqa_sql::expr::quote_ident(&self.label.name)
        )
    }
}

pub fn graph_catalog_entries(
    catalog: &CatalogReadView,
) -> Result<Vec<GraphCatalogEntry>, SQLError> {
    catalog
        .read_graph_names()?
        .into_iter()
        .map(|name| {
            let labels = catalog.graph_labels(&name)?.ok_or_else(|| {
                SQLError::Internal(format!("graph `{name}` disappeared from catalog snapshot"))
            })?;
            Ok(GraphCatalogEntry { name, labels })
        })
        .collect()
}

pub(super) const LABEL_ID_SEQUENCE: &str = "_label_id_seq";
const ENTRY_SEQUENCE_SUFFIX: &str = "_id_seq";

pub fn label_sequence_name(label: &str) -> String {
    format!("{label}{ENTRY_SEQUENCE_SUFFIX}")
}

pub(super) enum AGERelation {
    Label(AGELabelRelation),
    Sequence {
        graph: String,
        label: Option<GraphLabelInfo>,
    },
}

/// Only the catalog boundary resolves sequence names. A sequence must
/// belong to the selected live graph and (for entry IDs) a live label.
pub(super) fn resolve_age_relation(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    name: &str,
) -> Result<Option<AGERelation>, SQLError> {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    select_age_relation(catalog, resolution, name, &control, |graph, object| {
        let load_label = |name: &str| {
            catalog
                .graph_labels(graph)?
                .and_then(|labels| labels.into_iter().find(|label| label.name == name))
                .ok_or_else(|| SQLError::Internal(format!("missing selected AGE label {name}")))
        };
        let graph_name = graph.to_owned();
        Ok(match object {
            AGEObject::Label(name, _) => AGERelation::Label(AGELabelRelation {
                graph: graph_name,
                label: load_label(name)?,
            }),
            AGEObject::Sequence(label) => AGERelation::Sequence {
                graph: graph_name,
                label: label.map(load_label).transpose()?,
            },
        })
    })
}

pub fn resolve_age_label_relation(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    name: &str,
) -> Result<Option<AGELabelRelation>, SQLError> {
    Ok(match resolve_age_relation(catalog, resolution, name)? {
        Some(AGERelation::Label(relation)) => Some(relation),
        _ => None,
    })
}

pub fn resolve_age_label_relation_name(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    name: &str,
) -> Result<Option<String>, SQLError> {
    Ok(resolve_age_label_relation(catalog, resolution, name)?
        .map(|relation| relation.canonical_name()))
}

pub fn age_label_relation_schema(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    name: &str,
) -> Result<Option<Vec<(String, ColumnType)>>, SQLError> {
    age_label_relation_schema_with_control(
        catalog,
        resolution,
        name,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .map(|result| result.map(|output| output.into_parts().0))
}

pub fn age_label_relation_columns_with_control(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<uqa_core::memory::Produced<Vec<String>>>, SQLError> {
    select_age_relation(catalog, resolution, name, control, |_, object| {
        let mut output = uqa_core::memory::ProductionVec::new(*control);
        object.visit_columns(|name, _| {
            output.push_produced(control.copy_text(name)?)?;
            Ok(())
        })?;
        Ok(output.finish()?)
    })
}

pub fn age_label_relation_schema_with_control(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<
    Option<uqa_core::memory::Produced<uqa_sql::catalog::analysis::VirtualRelationSchema>>,
    SQLError,
> {
    select_age_relation(catalog, resolution, name, control, |_, object| {
        let mut output = uqa_core::memory::ProductionVec::new(*control);
        object.visit_columns(|name, ty| {
            let (ty, type_memory) = match ty {
                AGEField::Sequence(ty) => ty.clone_with_control(control)?,
                AGEField::Label(ty) => {
                    uqa_sql::catalog::system_catalog_domain_with_control(ty.oid(), control)?
                        .expect("AGE declaration")
                }
            }
            .into_parts();
            let (name, name_memory) = control.copy_text(name)?.into_parts();
            output.push_produced(
                control.finish((name, ty), control.combine(name_memory, type_memory))?,
            )?;
            Ok(())
        })?;
        Ok(output.finish()?)
    })
}

enum AGEObject<'a> {
    Label(&'a str, LabelKind),
    Sequence(Option<&'a str>),
}
enum AGEField {
    Label(AGEBaseType),
    Sequence(&'static ColumnType),
}
impl AGEObject<'_> {
    fn visit_columns(
        self,
        mut visit: impl FnMut(&'static str, AGEField) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        match self {
            Self::Label(_, kind) => {
                for column in age_columns(kind) {
                    visit(column.name(), AGEField::Label(column.data_type()))?;
                }
            }
            Self::Sequence(_) => {
                for (name, ty) in uqa_sql::schema::sequences::ROW_COLUMNS {
                    visit(name, AGEField::Sequence(ty))?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::catalog) enum AGEColumn {
    ID,
    Source,
    Target,
    Properties,
}
impl AGEColumn {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::ID => "id",
            Self::Source => "start_id",
            Self::Target => "end_id",
            Self::Properties => "properties",
        }
    }
    pub(super) const fn data_type(self) -> AGEBaseType {
        match self {
            Self::ID | Self::Source | Self::Target => AGEBaseType::GraphID,
            Self::Properties => AGEBaseType::Value,
        }
    }
    pub(super) const fn has_default(self) -> bool {
        matches!(self, Self::ID | Self::Properties)
    }
}

pub(in crate::catalog) fn age_columns(kind: LabelKind) -> &'static [AGEColumn] {
    use AGEColumn::{Properties, Source, Target, ID};
    match kind {
        LabelKind::Vertex => &[ID, Properties],
        LabelKind::Edge => &[ID, Source, Target, Properties],
    }
}

fn select_age_relation<T>(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
    select: impl FnOnce(&str, AGEObject<'_>) -> Result<T, SQLError>,
) -> Result<Option<T>, SQLError> {
    control.check()?;
    let reference = RelationIdentity::try_borrowed_reference(name).map_err(|error| {
        control
            .format(format_args!("invalid AGE label relation `{name}`: {error}"))
            .map(|text| SQLError::Internal(text.into_parts().0))
            .unwrap_or_else(Into::into)
    })?;
    let schema = reference
        .schema
        .map(|schema| control.format(format_args!("{schema}")))
        .transpose()?;
    let label = control.format(format_args!("{}", reference.name))?;
    let names = schema
        .as_ref()
        .map(|schema| schema.as_str())
        .into_iter()
        .chain(
            schema
                .is_none()
                .then_some(resolution.search_path())
                .into_iter()
                .flatten()
                .map(String::as_str),
        );
    for graph in names {
        control.check()?;
        if let Some(kind) = catalog.graph_label_kind(graph, &label)? {
            return select(graph, AGEObject::Label(&label, kind)).map(Some);
        }
        if label.as_str() == LABEL_ID_SEQUENCE && catalog.read_graph_exists(graph)? {
            return select(graph, AGEObject::Sequence(None)).map(Some);
        }
        if let Some(owner) = label.strip_suffix(ENTRY_SEQUENCE_SUFFIX) {
            if !owner.is_empty() && catalog.graph_label_kind(graph, owner)?.is_some() {
                return select(graph, AGEObject::Sequence(Some(owner))).map(Some);
            }
        }
    }
    Ok(None)
}

impl AGELabelRelation {
    pub fn includes_label(&self, label: &str) -> bool {
        self.label.name == self.label.kind.default_label_name() || self.label.name == label
    }
}
