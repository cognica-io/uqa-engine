//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project stored fields and transaction metadata through a SQL row type.

use super::{document_changes::DocumentChanges, table_read::TableRead};
use smallvec::SmallVec;
use std::collections::BTreeMap;
use std::sync::Arc;
use uqa_core::{DocId, Value};
use uqa_sql::catalog::table_definition::SharedTableDefinition;
use uqa_sql::schema::columns::SystemAttribute;
use uqa_sql::{ast::ColumnDef, SQLError};
use uqa_storage::read_control::StorageReadControl;
use uqa_storage::{document_store::Document, DocumentMetadata, DocumentStore, StoredDocument};

mod captured;
pub use captured::FilterProjection;

pub(crate) fn missing_candidate(table: &str, id: DocId) -> SQLError {
    SQLError::Internal(format!(
        "Filter consistency error: candidate {id} is missing from the document-field snapshot for table `{table}`"
    ))
}

/// Physical metadata describes the whole declared row in storage order. A scan may append executor-only columns after it.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum TupleHeaderProjection {
    #[default]
    ValuesOnly,
    PreserveHeader,
}

impl TupleHeaderProjection {
    /// A projection can carry its source tuple only if it preserves every table column in order.
    pub(super) fn for_columns(self, columns: &[String], definitions: &[ColumnDef]) -> Self {
        if self == Self::PreserveHeader
            && !definitions.is_empty()
            && columns
                .iter()
                .take(definitions.len())
                .eq(definitions.iter().map(|column| &column.name))
        {
            Self::PreserveHeader
        } else {
            Self::ValuesOnly
        }
    }

    pub(crate) fn retains_header(self) -> bool {
        self == Self::PreserveHeader
    }

    pub(super) fn stored_slot(
        self,
        metadata: DocumentMetadata,
        width: usize,
    ) -> crate::batch::TupleSlot {
        match self {
            Self::ValuesOnly => crate::batch::TupleSlot::Virtual,
            Self::PreserveHeader => crate::batch::TupleSlot::heap(metadata, width),
        }
    }
}

/// A stored row image keeps the header observed when it was formed. A table scan reads the current physical mark even when its row values come from an older snapshot.
#[derive(Clone, Copy)]
pub enum TupleHeaders<'a> {
    Stored,
    Live(&'a dyn TableRead, &'a StorageReadControl),
}

impl TupleHeaders<'_> {
    fn observe(self, metadata: DocumentMetadata) -> Result<DocumentMetadata, SQLError> {
        match self {
            Self::Stored => Ok(metadata),
            Self::Live(table, control) => table.observe_tuple_header(metadata, control),
        }
    }
}

/// The table generation, SQL row description and private changes selected for one command's field reads.
pub struct TableDocumentProjection {
    generated: crate::query::generated::GeneratedCatalog,
    table: Arc<dyn TableRead>,
    columns: SharedTableDefinition<Vec<ColumnDef>>,
    changes: Option<DocumentChanges>,
    control: Option<StorageReadControl>,
}

impl TableDocumentProjection {
    pub fn new(
        generated: crate::query::generated::GeneratedCatalog,
        table: Arc<dyn TableRead>,
        columns: SharedTableDefinition<Vec<ColumnDef>>,
        changes: Option<DocumentChanges>,
    ) -> Self {
        Self {
            table,
            generated,
            columns,
            changes,
            control: None,
        }
    }

    pub fn with_read_control(mut self, control: StorageReadControl) -> Self {
        self.control = Some(control);
        self
    }

    /// A bound scalar scan consumes one row at a time. Keep its immutable spill blocks until the reader closes, while reading each row at the time the scan asks for it.
    pub fn bind_fields(
        self,
        columns: &[String],
    ) -> Result<super::block::context::DocumentFieldReader<'_>, SQLError> {
        let scope = self
            .control
            .as_ref()
            .map(|control| {
                let mut scope = uqa_storage::mvcc::PrivateRecordReadScope::new(control);
                self.table
                    .read_documents()
                    .retain_point_reads(&mut scope, control)?;
                if let Some(changes) = &self.changes {
                    changes.retain_point_reads(&mut scope, control)?;
                }
                Ok::<_, uqa_storage::StorageBackendError>(scope)
            })
            .transpose()
            .map_err(|error| {
                crate::storage_errors::storage_error("open document field reader", &error)
            })?;
        let fields = columns.iter().map(String::as_str).collect::<Vec<_>>();
        Ok(Box::new(move |id| {
            let _active = &scope;
            Ok(self.read_fields(&[id], &fields)?.remove(&id))
        }))
    }

    pub fn read_fields(
        &self,
        ids: &[DocId],
        fields: &[&str],
    ) -> Result<BTreeMap<DocId, Vec<Value>>, SQLError> {
        let headers = self
            .control
            .as_ref()
            .map_or(TupleHeaders::Stored, |control| {
                TupleHeaders::Live(&*self.table, control)
            });
        let read_persisted = |ids: &[DocId]| {
            read_projection(
                &self.generated,
                &**self.table.read_documents(),
                ids,
                fields,
                &self.columns,
                headers,
            )
        };
        let Some(changes) = &self.changes else {
            return read_persisted(ids);
        };
        let mut persisted = SmallVec::<[DocId; 1]>::with_capacity(ids.len());
        let mut private = SmallVec::<[DocId; 1]>::new();
        for &id in ids {
            let presence = changes.change_presence(id).map_err(|error| {
                SQLError::Internal(format!("read private document projection failed: {error}"))
            })?;
            match presence {
                None => persisted.push(id),
                Some(true) => private.push(id),
                Some(false) => {}
            }
        }
        let mut rows = read_persisted(&persisted)?;
        rows.extend(read_projection(
            &self.generated,
            changes,
            &private,
            fields,
            &self.columns,
            headers,
        )?);
        Ok(rows)
    }
}

/// Read only requested fields and tuple metadata. Complete rows are needed only when a requested virtual generated expression must be evaluated.
pub fn read_document_projection(
    source: &dyn DocumentStore,
    ids: &[DocId],
    fields: &[&str],
    definitions: &[ColumnDef],
) -> Result<BTreeMap<DocId, Vec<Value>>, SQLError> {
    read_projection(
        &super::generated::GeneratedCatalog::default(),
        source,
        ids,
        fields,
        definitions,
        TupleHeaders::Stored,
    )
}

pub(crate) fn read_projection(
    catalog: &dyn crate::query::generated::GeneratedColumnCatalog,
    source: &dyn DocumentStore,
    ids: &[DocId],
    fields: &[&str],
    definitions: &[ColumnDef],
    headers: TupleHeaders<'_>,
) -> Result<BTreeMap<DocId, Vec<Value>>, SQLError> {
    let requested = fields
        .iter()
        .map(|field| (*field).to_string())
        .collect::<Vec<_>>();
    if super::generated::projection_contains_virtual_generated_column(definitions, &requested) {
        let documents = source.get_stored_many(ids).map_err(|error| {
            crate::storage_errors::storage_error("read generated document projection", &error)
        })?;
        return documents
            .into_iter()
            .map(|(id, mut document)| {
                Ok((
                    id,
                    project_stored_row(catalog, &mut document, &requested, definitions, headers)?,
                ))
            })
            .collect();
    }
    let mut rows = source.get_fields_multi(ids, fields).map_err(|error| {
        crate::storage_errors::storage_error("read document projection", &error)
    })?;
    let tuple_fields: SmallVec<[_; 2]> = fields
        .iter()
        .enumerate()
        .filter_map(|(index, field)| tuple_field(field, definitions).map(|read| (index, read)))
        .collect();
    if tuple_fields.is_empty() {
        return Ok(rows);
    }
    let headers = if tuple_fields.iter().any(|&(_, attr)| reads_mark(attr)) {
        headers
    } else {
        TupleHeaders::Stored
    };
    for (id, values) in &mut rows {
        if values.len() != fields.len() {
            return Err(SQLError::Internal(format!(
                "document {id} returned {} fields for a {}-field projection",
                values.len(),
                fields.len(),
            )));
        }
        let mut metadata = None;
        for &(index, read) in &tuple_fields {
            values[index] = read_tuple_field(
                source,
                *id,
                fields[index],
                read,
                definitions.is_empty(),
                &mut metadata,
                headers,
            )?;
        }
    }
    Ok(rows)
}

fn tuple_field(column: &str, definitions: &[ColumnDef]) -> Option<SystemAttribute> {
    tuple_attribute_field(SystemAttribute::from_name(column)?, definitions)
}

fn tuple_attribute_field(
    attribute: SystemAttribute,
    definitions: &[ColumnDef],
) -> Option<SystemAttribute> {
    (attribute != SystemAttribute::TableOID
        && !definitions
            .iter()
            .any(|definition| definition.name == attribute.name()))
    .then_some(attribute)
}

fn reads_mark(attribute: SystemAttribute) -> bool {
    matches!(
        attribute,
        SystemAttribute::DeletingTransaction
            | SystemAttribute::InsertingCommand
            | SystemAttribute::DeletingCommand
    )
}

pub(crate) fn tuple_value(attribute: SystemAttribute, metadata: DocumentMetadata) -> Value {
    match attribute {
        SystemAttribute::InsertingTransaction => metadata
            .tuple_xmin()
            .map_or(Value::Null, |xid| Value::Int(i64::from(xid))),
        SystemAttribute::DeletingTransaction => {
            metadata.tuple_location().map_or(Value::Null, |_| {
                Value::Int(
                    metadata
                        .tuple_xmax()
                        .map_or(0, |xmax| i64::from(xmax.raw().get())),
                )
            })
        }
        SystemAttribute::InsertingCommand | SystemAttribute::DeletingCommand => metadata
            .tuple_command_id()
            .map_or(Value::Null, |command| Value::Int(i64::from(command))),
        SystemAttribute::TupleLocation => {
            metadata.tuple_location().map_or(Value::Null, |location| {
                Value::TupleIdentifier(location.identifier())
            })
        }
        SystemAttribute::TableOID => unreachable!("table identity belongs to the relation"),
    }
}

fn read_tuple_field(
    source: &dyn DocumentStore,
    id: DocId,
    column: &str,
    attribute: SystemAttribute,
    dynamic: bool,
    cached: &mut Option<DocumentMetadata>,
    headers: TupleHeaders<'_>,
) -> Result<Value, SQLError> {
    if dynamic {
        if let Some(value) = source.get_field(id, column).map_err(|error| {
            crate::storage_errors::storage_error(&format!("read dynamic {column} field"), &error)
        })? {
            return Ok(value);
        }
    }
    let metadata = match *cached {
        Some(metadata) => metadata,
        None => {
            let metadata = source
                .get_metadata(id)
                .map_err(|error| {
                    crate::storage_errors::storage_error("read projected tuple metadata", &error)
                })?
                .unwrap_or_default();
            let metadata = headers.observe(metadata)?;
            *cached = Some(metadata);
            metadata
        }
    };
    Ok(tuple_value(attribute, metadata))
}

pub fn projections_use_tuple_metadata(
    columns: &[String],
    definitions: &[uqa_sql::ast::ColumnDef],
) -> bool {
    columns
        .iter()
        .any(|column| tuple_field(column, definitions).is_some())
}

pub fn materialize_tuple_fields(
    document: &mut StoredDocument,
    definitions: &[ColumnDef],
    attributes: impl IntoIterator<Item = SystemAttribute>,
) {
    materialize_tuple_fields_with_headers(document, definitions, attributes, TupleHeaders::Stored)
        .expect("stored tuple headers require no physical read");
}

pub fn materialize_tuple_fields_with_headers(
    document: &mut StoredDocument,
    definitions: &[ColumnDef],
    attributes: impl IntoIterator<Item = SystemAttribute>,
    headers: TupleHeaders<'_>,
) -> Result<(), SQLError> {
    let mut observed = None;
    for attribute in attributes {
        let name = attribute.name();
        if document.fields().contains_key(name) {
            continue;
        }
        if let Some(read) = tuple_attribute_field(attribute, definitions) {
            let metadata = if reads_mark(read) {
                match observed {
                    Some(metadata) => metadata,
                    None => {
                        let metadata = headers.observe(document.metadata())?;
                        observed = Some(metadata);
                        metadata
                    }
                }
            } else {
                document.metadata()
            };
            let value = tuple_value(read, metadata);
            document.fields_mut().insert(name.into(), value);
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub enum TupleProjectionMetadata {
    Stored(DocumentMetadata),
    Copied(DocumentMetadata),
    Formed(uqa_sql::expr::composites::FormedTupleHeader),
}

impl From<DocumentMetadata> for TupleProjectionMetadata {
    fn from(metadata: DocumentMetadata) -> Self {
        Self::Stored(metadata)
    }
}

pub fn project_document_column(
    document: &Document,
    metadata: impl Into<TupleProjectionMetadata>,
    column: &str,
    definitions: &[uqa_sql::ast::ColumnDef],
) -> Value {
    let Some(read) = tuple_field(column, definitions) else {
        return document.get(column).cloned().unwrap_or(Value::Null);
    };
    if definitions.is_empty() {
        if let Some(value) = document.get(column) {
            return value.clone();
        }
    }
    match metadata.into() {
        TupleProjectionMetadata::Copied(_) if read == SystemAttribute::TupleLocation => {
            Value::TupleIdentifier(uqa_core::TupleIdentifier::INVALID)
        }
        TupleProjectionMetadata::Stored(metadata) | TupleProjectionMetadata::Copied(metadata) => {
            tuple_value(read, metadata)
        }
        TupleProjectionMetadata::Formed(header) => header
            .attribute(read)
            .expect("tuple fields exclude the relation OID"),
    }
}

/// Project a complete stored row and resolve its mutable system attributes once for all requested columns.
pub(crate) fn project_stored_row(
    catalog: &dyn crate::query::generated::GeneratedColumnCatalog,
    document: &mut StoredDocument,
    columns: &[String],
    definitions: &[ColumnDef],
    headers: TupleHeaders<'_>,
) -> Result<Vec<Value>, SQLError> {
    project_stored_row_image(
        catalog,
        document,
        columns,
        definitions,
        headers,
        TupleHeaderProjection::ValuesOnly,
    )
    .map(|(values, _)| values)
}

pub(super) fn project_stored_row_image(
    catalog: &dyn crate::query::generated::GeneratedColumnCatalog,
    document: &mut StoredDocument,
    columns: &[String],
    definitions: &[ColumnDef],
    headers: TupleHeaders<'_>,
    projection: TupleHeaderProjection,
) -> Result<(Vec<Value>, DocumentMetadata), SQLError> {
    super::generated::materialize_projected_virtual_generated_columns(
        catalog,
        definitions,
        document.fields_mut(),
        columns,
    )?;
    let needs_mark = columns.iter().any(|column| {
        tuple_field(column, definitions).is_some_and(reads_mark)
            && !(definitions.is_empty() && document.fields().contains_key(column.as_str()))
    });
    let metadata = if projection.retains_header() || needs_mark {
        headers.observe(document.metadata())?
    } else {
        document.metadata()
    };
    let values = columns
        .iter()
        .map(|column| project_document_column(document.fields(), metadata, column, definitions))
        .collect();
    Ok((values, metadata))
}

pub fn project_stored_document_column(
    document: &StoredDocument,
    column: &str,
    definitions: &[uqa_sql::ast::ColumnDef],
) -> Value {
    project_document_column(document.fields(), document.metadata(), column, definitions)
}
