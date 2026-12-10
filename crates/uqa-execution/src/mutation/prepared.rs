//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Typed prepared rewrite/delete trees and their private spill codec.

use std::collections::BTreeMap;

use super::candidate::PhysicalDocumentIdentity;
use uqa_core::{DocId, Value};
use uqa_sql::SQLError;
use uqa_storage::document_store::Document;
use uqa_storage::{document_store::image::DocumentImageHeader, DocumentMetadata};

mod rows;
pub use rows::{
    decode_prepared_mutation_action_row, prepared_mutation_action_schema,
    push_prepared_mutation_action,
};

const PREPARED_MUTATION_CODEC_VERSION: i64 = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedDocumentRewrite {
    pub table: String,
    pub doc_id: DocId,
    pub destination: Option<(String, DocId)>,
    /// The table the `UPDATE` named for a row it moves to another partition, whose triggers fire for the referenced keys the row held.
    pub moved_through: Option<String>,
    /// The identity within its own table the row moves to because its integer primary key changed, decided once when the rewrite is prepared so that every later stage moves it to the same one.
    pub relocation: Option<DocId>,
    pub partition_move_delete: Option<Box<PreparedDocumentDelete>>,
    pub old_document: Document,
    pub new_document: Document,
    /// Tuple header of the arriving row in its destination relation. A trigger-suppressed partition insertion has no arriving row.
    pub new_metadata: DocumentMetadata,
    pub index_values: Option<Document>,
    pub capture_partition_move_update_transition: bool,
    /// The referential action that prepared the rewrite, if one did.
    pub referential_action: Option<Box<ReferentialRewrite>>,
}

impl PreparedDocumentRewrite {
    /// The version staged in the command overlay and written to the destination relation.
    pub fn replacement(&self) -> IndexedDocument<'_> {
        IndexedDocument {
            row: uqa_storage::StoredDocument::with_metadata(
                self.new_document.clone(),
                self.new_metadata,
            ),
            index_values: self.index_values.as_ref(),
        }
    }

    pub fn is_partition_move_delete(&self) -> bool {
        self.partition_move_delete.is_some()
    }

    /// The columns the referential action that prepared the rewrite sets, which select its `UPDATE OF` triggers.
    pub fn referential_columns(&self) -> Option<&[String]> {
        self.referential_action
            .as_deref()
            .map(|action| action.columns.as_slice())
    }
}

/// A staged tuple and the B-tree keys already formed for this particular version. Physical publication consumes the keys even after the statement's overlay has closed.
pub struct IndexedDocument<'a> {
    pub row: uqa_storage::StoredDocument,
    pub index_values: Option<&'a Document>,
}

impl From<uqa_storage::StoredDocument> for IndexedDocument<'_> {
    fn from(row: uqa_storage::StoredDocument) -> Self {
        Self {
            row,
            index_values: None,
        }
    }
}

/// The referential action of a foreign key that rewrites a row of its table, which `PostgreSQL` performs as a statement of its own.
#[derive(Debug, Clone, PartialEq)]
pub struct ReferentialRewrite {
    /// The table of the foreign key, which the action's statement names.
    pub relation: String,
    /// The columns the action sets.
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedDocumentDelete {
    pub table: String,
    pub doc_id: DocId,
    pub document: Document,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedDocumentInsert {
    pub table: String,
    pub doc_id: DocId,
    pub document: Document,
    pub metadata: DocumentMetadata,
    pub index_values: Option<Document>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreparedMutationAction {
    Insert(PreparedDocumentInsert),
    Rewrite(PreparedDocumentRewrite),
    Delete(PreparedDocumentDelete),
}

impl PreparedMutationAction {
    /// The rows the action writes: the row it inserts or deletes, or the row it rewrites with the identity a moved row takes.
    pub fn written_rows(&self) -> Vec<PhysicalDocumentIdentity> {
        let identity = |table: &str, doc_id: DocId| PhysicalDocumentIdentity {
            table: table.to_string(),
            doc_id,
        };
        match self {
            Self::Insert(insert) => vec![identity(&insert.table, insert.doc_id)],
            Self::Delete(delete) => vec![identity(&delete.table, delete.doc_id)],
            Self::Rewrite(rewrite) => std::iter::once(identity(&rewrite.table, rewrite.doc_id))
                .chain(
                    rewrite
                        .destination
                        .as_ref()
                        .map(|(table, doc_id)| identity(table, *doc_id)),
                )
                .chain(
                    rewrite
                        .relocation
                        .map(|doc_id| identity(&rewrite.table, doc_id)),
                )
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreparedInsertConflict {
    Unresolved,
    Insert {
        doc_id: DocId,
        supplied: bool,
        metadata: DocumentMetadata,
        index_values: Option<Document>,
    },
    Skip,
    Updated(PreparedDocumentRewrite),
}

pub fn encode_prepared_doc_id(doc_id: DocId) -> Value {
    Value::Bytes(doc_id.to_be_bytes().to_vec())
}

pub fn decode_prepared_doc_id(value: Value, context: &str) -> Result<DocId, SQLError> {
    let Value::Bytes(bytes) = value else {
        return Err(SQLError::Internal(format!(
            "{context} has a non-binary document id"
        )));
    };
    let bytes: [u8; std::mem::size_of::<DocId>()] = bytes
        .try_into()
        .map_err(|_| SQLError::Internal(format!("{context} has an invalid document id width")))?;
    Ok(DocId::from_be_bytes(bytes))
}

fn take_codec_version(fields: &mut BTreeMap<String, Value>, context: &str) -> Result<(), SQLError> {
    match fields.remove("version") {
        Some(Value::Int(PREPARED_MUTATION_CODEC_VERSION)) => Ok(()),
        Some(Value::Int(version)) => Err(SQLError::Internal(format!(
            "{context} has unsupported codec version {version}"
        ))),
        _ => Err(SQLError::Internal(format!(
            "{context} has no valid codec version"
        ))),
    }
}

fn reject_unknown_fields(fields: &BTreeMap<String, Value>, context: &str) -> Result<(), SQLError> {
    if fields.is_empty() {
        return Ok(());
    }
    Err(SQLError::Internal(format!(
        "{context} has unknown field `{}`",
        fields.keys().next().expect("non-empty map")
    )))
}

fn encode_header(
    fields: &mut Document,
    metadata: DocumentMetadata,
    index_values: Option<Document>,
) {
    fields.insert(
        "tuple_header".into(),
        Value::Bytes(DocumentImageHeader::from(metadata).as_ref().to_vec()),
    );
    if let Some(values) = index_values {
        fields.insert("index_values".into(), Value::Map(values));
    }
}

fn take_header(fields: &mut Document) -> Result<(DocumentMetadata, Option<Document>), SQLError> {
    let Some(Value::Bytes(bytes)) = fields.remove("tuple_header") else {
        return Err(SQLError::Internal(
            "prepared row has no tuple header".into(),
        ));
    };
    let header = DocumentImageHeader::decode(&bytes).map_err(|error| {
        crate::storage_errors::storage_error("decode prepared tuple header", &error)
    })?;
    let values = match fields.remove("index_values") {
        Some(Value::Map(values)) => Some(values),
        None => None,
        Some(_) => return Err(SQLError::Internal("invalid prepared index keys".into())),
    };
    Ok((header, values))
}

pub fn encode_prepared_document_rewrite(prepared: PreparedDocumentRewrite) -> Value {
    let mut fields = BTreeMap::from([
        (
            "version".into(),
            Value::Int(PREPARED_MUTATION_CODEC_VERSION),
        ),
        ("table".into(), Value::Str(prepared.table)),
        ("doc_id".into(), encode_prepared_doc_id(prepared.doc_id)),
        (
            "destination".into(),
            prepared.destination.map_or(Value::Null, |(table, doc_id)| {
                Value::Map(BTreeMap::from([
                    ("table".into(), Value::Str(table)),
                    ("doc_id".into(), encode_prepared_doc_id(doc_id)),
                ]))
            }),
        ),
        (
            "moved_through".into(),
            prepared.moved_through.map_or(Value::Null, Value::Str),
        ),
        (
            "relocation".into(),
            prepared
                .relocation
                .map_or(Value::Null, encode_prepared_doc_id),
        ),
        (
            "partition_move_delete".into(),
            prepared
                .partition_move_delete
                .map_or(Value::Null, |delete| {
                    encode_prepared_document_delete(*delete)
                }),
        ),
        ("old".into(), Value::Map(prepared.old_document)),
        ("new".into(), Value::Map(prepared.new_document)),
        (
            "capture_partition_move_update_transition".into(),
            Value::Bool(prepared.capture_partition_move_update_transition),
        ),
        (
            "referential_action".into(),
            prepared.referential_action.map_or(Value::Null, |action| {
                Value::Map(BTreeMap::from([
                    ("relation".into(), Value::Str(action.relation)),
                    (
                        "columns".into(),
                        Value::List(action.columns.into_iter().map(Value::Str).collect()),
                    ),
                ]))
            }),
        ),
    ]);
    encode_header(&mut fields, prepared.new_metadata, prepared.index_values);
    Value::Map(fields)
}

#[expect(clippy::too_many_lines, reason = "preserves DML lock and event order")]
pub fn decode_prepared_document_rewrite(value: Value) -> Result<PreparedDocumentRewrite, SQLError> {
    let Value::Map(mut fields) = value else {
        return Err(SQLError::Internal(
            "prepared rewrite spill payload is not a map".into(),
        ));
    };
    take_codec_version(&mut fields, "prepared rewrite spill payload")?;
    let table = match fields.remove("table") {
        Some(Value::Str(table)) => table,
        _ => {
            return Err(SQLError::Internal(
                "prepared rewrite spill payload has no table".into(),
            ))
        }
    };
    let doc_id = decode_prepared_doc_id(
        fields.remove("doc_id").ok_or_else(|| {
            SQLError::Internal("prepared rewrite spill payload has no document id".into())
        })?,
        "prepared rewrite spill payload",
    )?;
    let destination = match fields.remove("destination") {
        Some(Value::Null) | None => None,
        Some(Value::Map(mut destination)) => {
            let table = match destination.remove("table") {
                Some(Value::Str(table)) => table,
                _ => {
                    return Err(SQLError::Internal(
                        "prepared rewrite destination has no table".into(),
                    ))
                }
            };
            let doc_id = decode_prepared_doc_id(
                destination.remove("doc_id").ok_or_else(|| {
                    SQLError::Internal("prepared rewrite destination has no document id".into())
                })?,
                "prepared rewrite destination",
            )?;
            reject_unknown_fields(&destination, "prepared rewrite destination")?;
            Some((table, doc_id))
        }
        Some(_) => {
            return Err(SQLError::Internal(
                "prepared rewrite destination is not a map".into(),
            ))
        }
    };
    let moved_through = match fields.remove("moved_through") {
        Some(Value::Null) => None,
        Some(Value::Str(table)) => Some(table),
        _ => {
            return Err(SQLError::Internal(
                "prepared rewrite spill payload has no moved-through relation".into(),
            ))
        }
    };
    let relocation = match fields.remove("relocation") {
        Some(Value::Null) => None,
        Some(doc_id) => Some(decode_prepared_doc_id(
            doc_id,
            "prepared rewrite relocation",
        )?),
        None => {
            return Err(SQLError::Internal(
                "prepared rewrite spill payload has no relocation".into(),
            ))
        }
    };
    let partition_move_delete = match fields.remove("partition_move_delete") {
        Some(Value::Null) | None => None,
        Some(delete) => Some(Box::new(decode_prepared_document_delete(delete)?)),
    };
    let old_document = match fields.remove("old") {
        Some(Value::Map(document)) => document,
        _ => {
            return Err(SQLError::Internal(
                "prepared rewrite spill payload has no old document".into(),
            ))
        }
    };
    let new_document = match fields.remove("new") {
        Some(Value::Map(document)) => document,
        _ => {
            return Err(SQLError::Internal(
                "prepared rewrite spill payload has no new document".into(),
            ))
        }
    };
    let (new_metadata, index_values) = take_header(&mut fields)?;
    let capture_partition_move_update_transition = match fields
        .remove("capture_partition_move_update_transition")
    {
        Some(Value::Bool(capture)) => capture,
        _ => {
            return Err(SQLError::Internal(
                "prepared rewrite spill payload has no partition movement transition mode".into(),
            ))
        }
    };
    let referential_action = match fields.remove("referential_action") {
        Some(Value::Null) => None,
        Some(action) => Some(Box::new(decode_referential_rewrite(action)?)),
        None => {
            return Err(SQLError::Internal(
                "prepared rewrite spill payload has no referential action".into(),
            ))
        }
    };
    reject_unknown_fields(&fields, "prepared rewrite spill payload")?;
    Ok(PreparedDocumentRewrite {
        table,
        doc_id,
        destination,
        moved_through,
        relocation,
        partition_move_delete,
        old_document,
        new_document,
        new_metadata,
        index_values,
        capture_partition_move_update_transition,
        referential_action,
    })
}

fn decode_referential_rewrite(value: Value) -> Result<ReferentialRewrite, SQLError> {
    let Value::Map(mut fields) = value else {
        return Err(SQLError::Internal(
            "prepared rewrite referential action is not a map".into(),
        ));
    };
    let relation = match fields.remove("relation") {
        Some(Value::Str(relation)) => relation,
        _ => {
            return Err(SQLError::Internal(
                "prepared rewrite referential action has no relation".into(),
            ))
        }
    };
    let columns = match fields.remove("columns") {
        Some(Value::List(columns)) => columns
            .into_iter()
            .map(|column| match column {
                Value::Str(column) => Ok(column),
                _ => Err(SQLError::Internal(
                    "prepared rewrite referential action has a non-text column".into(),
                )),
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => {
            return Err(SQLError::Internal(
                "prepared rewrite referential action has no column list".into(),
            ))
        }
    };
    reject_unknown_fields(&fields, "prepared rewrite referential action")?;
    Ok(ReferentialRewrite { relation, columns })
}

pub fn encode_prepared_document_delete(prepared: PreparedDocumentDelete) -> Value {
    Value::Map(BTreeMap::from([
        (
            "version".into(),
            Value::Int(PREPARED_MUTATION_CODEC_VERSION),
        ),
        ("table".into(), Value::Str(prepared.table)),
        ("doc_id".into(), encode_prepared_doc_id(prepared.doc_id)),
        ("document".into(), Value::Map(prepared.document)),
    ]))
}

pub fn decode_prepared_document_delete(value: Value) -> Result<PreparedDocumentDelete, SQLError> {
    let Value::Map(mut fields) = value else {
        return Err(SQLError::Internal(
            "prepared delete spill payload is not a map".into(),
        ));
    };
    take_codec_version(&mut fields, "prepared delete spill payload")?;
    let table = match fields.remove("table") {
        Some(Value::Str(table)) => table,
        _ => {
            return Err(SQLError::Internal(
                "prepared delete spill payload has no table".into(),
            ))
        }
    };
    let doc_id = decode_prepared_doc_id(
        fields.remove("doc_id").ok_or_else(|| {
            SQLError::Internal("prepared delete spill payload has no document id".into())
        })?,
        "prepared delete spill payload",
    )?;
    let document = match fields.remove("document") {
        Some(Value::Map(document)) => document,
        _ => {
            return Err(SQLError::Internal(
                "prepared delete spill payload has no document".into(),
            ))
        }
    };
    reject_unknown_fields(&fields, "prepared delete spill payload")?;
    Ok(PreparedDocumentDelete {
        table,
        doc_id,
        document,
    })
}

pub fn encode_prepared_insert_conflict(prepared: PreparedInsertConflict) -> Value {
    let mut fields = BTreeMap::from([(
        "version".into(),
        Value::Int(PREPARED_MUTATION_CODEC_VERSION),
    )]);
    match prepared {
        PreparedInsertConflict::Unresolved => {
            fields.insert("kind".into(), Value::Str("unresolved".into()));
        }
        PreparedInsertConflict::Insert {
            doc_id,
            supplied,
            metadata,
            index_values,
        } => {
            fields.insert("kind".into(), Value::Str("insert".into()));
            fields.insert("doc_id".into(), encode_prepared_doc_id(doc_id));
            fields.insert("supplied".into(), Value::Bool(supplied));
            encode_header(&mut fields, metadata, index_values);
        }
        PreparedInsertConflict::Skip => {
            fields.insert("kind".into(), Value::Str("skip".into()));
        }
        PreparedInsertConflict::Updated(rewrite) => {
            fields.insert("kind".into(), Value::Str("updated".into()));
            fields.insert("rewrite".into(), encode_prepared_document_rewrite(rewrite));
        }
    }
    Value::Map(fields)
}

pub fn decode_prepared_insert_conflict(value: Value) -> Result<PreparedInsertConflict, SQLError> {
    let Value::Map(mut fields) = value else {
        return Err(SQLError::Internal(
            "prepared INSERT conflict payload is not a map".into(),
        ));
    };
    take_codec_version(&mut fields, "prepared INSERT conflict payload")?;
    let kind = match fields.remove("kind") {
        Some(Value::Str(kind)) => kind,
        _ => {
            return Err(SQLError::Internal(
                "prepared INSERT conflict payload has no kind".into(),
            ))
        }
    };
    let prepared = match kind.as_str() {
        "unresolved" => PreparedInsertConflict::Unresolved,
        "insert" => {
            let (metadata, index_values) = take_header(&mut fields)?;
            PreparedInsertConflict::Insert {
                metadata,
                index_values,
                doc_id: decode_prepared_doc_id(
                    fields.remove("doc_id").ok_or_else(|| {
                        SQLError::Internal(
                            "prepared INSERT payload has no document identity".into(),
                        )
                    })?,
                    "prepared INSERT action",
                )?,
                supplied: match fields.remove("supplied") {
                    Some(Value::Bool(supplied)) => supplied,
                    _ => {
                        return Err(SQLError::Internal(
                            "prepared INSERT payload has no supplied-id flag".into(),
                        ))
                    }
                },
            }
        }
        "skip" => PreparedInsertConflict::Skip,
        "updated" => PreparedInsertConflict::Updated(decode_prepared_document_rewrite(
            fields.remove("rewrite").ok_or_else(|| {
                SQLError::Internal("prepared INSERT conflict payload has no rewrite plan".into())
            })?,
        )?),
        _ => {
            return Err(SQLError::Internal(format!(
                "prepared INSERT conflict payload has unknown kind `{kind}`"
            )))
        }
    };
    reject_unknown_fields(&fields, "prepared INSERT conflict payload")?;
    Ok(prepared)
}

pub fn encode_prepared_mutation_action(action: PreparedMutationAction) -> Value {
    let (kind, plan) = match action {
        PreparedMutationAction::Insert(insert) => {
            let mut fields = BTreeMap::from([
                ("table".into(), Value::Str(insert.table)),
                ("doc_id".into(), encode_prepared_doc_id(insert.doc_id)),
                ("document".into(), Value::Map(insert.document)),
            ]);
            encode_header(&mut fields, insert.metadata, insert.index_values);
            ("insert", Value::Map(fields))
        }
        PreparedMutationAction::Rewrite(rewrite) => {
            ("rewrite", encode_prepared_document_rewrite(rewrite))
        }
        PreparedMutationAction::Delete(delete) => {
            ("delete", encode_prepared_document_delete(delete))
        }
    };
    Value::Map(BTreeMap::from([
        (
            "version".into(),
            Value::Int(PREPARED_MUTATION_CODEC_VERSION),
        ),
        ("kind".into(), Value::Str(kind.into())),
        ("plan".into(), plan),
    ]))
}

pub fn decode_prepared_mutation_action(value: Value) -> Result<PreparedMutationAction, SQLError> {
    let Value::Map(mut fields) = value else {
        return Err(SQLError::Internal(
            "prepared mutation action payload is not a map".into(),
        ));
    };
    take_codec_version(&mut fields, "prepared mutation action payload")?;
    let kind = match fields.remove("kind") {
        Some(Value::Str(kind)) => kind,
        _ => {
            return Err(SQLError::Internal(
                "prepared mutation action payload has no kind".into(),
            ))
        }
    };
    let plan = fields
        .remove("plan")
        .ok_or_else(|| SQLError::Internal("prepared mutation action payload has no plan".into()))?;
    reject_unknown_fields(&fields, "prepared mutation action payload")?;
    match kind.as_str() {
        "insert" => {
            let Value::Map(mut fields) = plan else {
                return Err(SQLError::Internal(
                    "prepared insert action plan is not a map".into(),
                ));
            };
            let table = match fields.remove("table") {
                Some(Value::Str(table)) => table,
                _ => {
                    return Err(SQLError::Internal(
                        "prepared insert action plan has no table".into(),
                    ))
                }
            };
            let doc_id = decode_prepared_doc_id(
                fields.remove("doc_id").ok_or_else(|| {
                    SQLError::Internal("prepared insert action plan has no document id".into())
                })?,
                "prepared insert action plan",
            )?;
            let document = match fields.remove("document") {
                Some(Value::Map(document)) => document,
                _ => {
                    return Err(SQLError::Internal(
                        "prepared insert action plan has no document".into(),
                    ))
                }
            };
            let (metadata, index_values) = take_header(&mut fields)?;
            reject_unknown_fields(&fields, "prepared insert action plan")?;
            Ok(PreparedMutationAction::Insert(PreparedDocumentInsert {
                table,
                doc_id,
                document,
                metadata,
                index_values,
            }))
        }
        "rewrite" => Ok(PreparedMutationAction::Rewrite(
            decode_prepared_document_rewrite(plan)?,
        )),
        "delete" => Ok(PreparedMutationAction::Delete(
            decode_prepared_document_delete(plan)?,
        )),
        _ => Err(SQLError::Internal(format!(
            "prepared mutation action payload has unknown kind `{kind}`"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(key: &str, value: i64) -> Document {
        BTreeMap::from([(key.to_string(), Value::Int(value))])
    }

    fn row_version(offset: u16) -> DocumentMetadata {
        DocumentMetadata::with_tuple_xmin(u32::MAX)
            .with_tuple_location(uqa_core::TupleLocation::new(27, offset).unwrap())
            .with_tuple_command_id(u32::from(offset))
    }

    fn rewrite() -> PreparedDocumentRewrite {
        PreparedDocumentRewrite {
            table: "public.source".into(),
            doc_id: 7,
            destination: Some(("public.destination".into(), 9)),
            moved_through: Some("public.root".into()),
            relocation: None,
            partition_move_delete: Some(Box::new(PreparedDocumentDelete {
                table: "public.source".into(),
                doc_id: 7,
                document: document("id", 7),
            })),
            old_document: document("value", 1),
            new_document: document("value", 2),
            index_values: None,
            new_metadata: DocumentMetadata::default(),
            capture_partition_move_update_transition: true,
            referential_action: None,
        }
    }

    fn referential_rewrite() -> PreparedDocumentRewrite {
        PreparedDocumentRewrite {
            table: "public.child".into(),
            doc_id: 11,
            destination: None,
            moved_through: None,
            relocation: Some(1 << 62),
            partition_move_delete: None,
            old_document: document("parent", 7),
            new_document: document("parent", 9),
            index_values: Some(Document::from([(
                "physical".into(),
                Value::Row(vec![Value::Int(7)].into()),
            )])),
            new_metadata: row_version(5),
            capture_partition_move_update_transition: false,
            referential_action: Some(Box::new(ReferentialRewrite {
                relation: "public.child".into(),
                columns: vec!["parent".into(), "status".into()],
            })),
        }
    }

    #[test]
    fn prepared_rewrite_and_delete_codec_round_trip() {
        for expected in [rewrite(), referential_rewrite()] {
            let actual = decode_prepared_document_rewrite(encode_prepared_document_rewrite(
                expected.clone(),
            ))
            .unwrap();
            assert_eq!(actual, expected);
        }
        let expected_delete = PreparedDocumentDelete {
            table: "public.parent".into(),
            doc_id: 3,
            document: document("id", 3),
        };
        let actual_delete = decode_prepared_document_delete(encode_prepared_document_delete(
            expected_delete.clone(),
        ))
        .unwrap();
        assert_eq!(actual_delete, expected_delete);
    }

    #[test]
    fn prepared_codec_rejects_version_width_and_unknown_fields() {
        for version in [
            PREPARED_MUTATION_CODEC_VERSION - 1,
            PREPARED_MUTATION_CODEC_VERSION + 1,
        ] {
            let mut wrong_version = match encode_prepared_document_rewrite(rewrite()) {
                Value::Map(fields) => fields,
                _ => unreachable!(),
            };
            wrong_version.insert("version".into(), Value::Int(version));
            assert!(decode_prepared_document_rewrite(Value::Map(wrong_version)).is_err());
        }

        assert!(decode_prepared_doc_id(Value::Bytes(vec![0; 3]), "test identity").is_err());

        let mut unknown_field = match encode_prepared_document_delete(PreparedDocumentDelete {
            table: "public.items".into(),
            doc_id: 1,
            document: document("id", 1),
        }) {
            Value::Map(fields) => fields,
            _ => unreachable!(),
        };
        unknown_field.insert("unexpected".into(), Value::Null);
        assert!(decode_prepared_document_delete(Value::Map(unknown_field)).is_err());

        for invalid in [
            Value::Int(1),
            Value::Map(BTreeMap::from([(
                "columns".into(),
                Value::List(vec![Value::Str("parent".into())]),
            )])),
            Value::Map(BTreeMap::from([
                ("relation".into(), Value::Str("public.child".into())),
                ("columns".into(), Value::List(vec![Value::Int(1)])),
            ])),
        ] {
            let mut invalid_action = match encode_prepared_document_rewrite(referential_rewrite()) {
                Value::Map(fields) => fields,
                _ => unreachable!(),
            };
            invalid_action.insert("referential_action".into(), invalid);
            assert!(decode_prepared_document_rewrite(Value::Map(invalid_action)).is_err());
        }
    }

    #[test]
    fn prepared_insert_conflict_codec_round_trips_every_action() {
        for expected in [
            PreparedInsertConflict::Unresolved,
            PreparedInsertConflict::Insert {
                doc_id: 23,
                supplied: true,
                index_values: None,
                metadata: row_version(9),
            },
            PreparedInsertConflict::Skip,
            PreparedInsertConflict::Updated(rewrite()),
        ] {
            let actual =
                decode_prepared_insert_conflict(encode_prepared_insert_conflict(expected.clone()))
                    .unwrap();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn prepared_insert_conflict_codec_rejects_malformed_payloads() {
        assert!(decode_prepared_insert_conflict(Value::Str("skip".into())).is_err());

        let mut missing_width =
            match encode_prepared_insert_conflict(PreparedInsertConflict::Insert {
                doc_id: 23,
                supplied: false,
                index_values: None,
                metadata: row_version(11),
            }) {
                Value::Map(fields) => fields,
                _ => unreachable!(),
            };
        missing_width.insert("doc_id".into(), Value::Bytes(vec![0; 3]));
        assert!(decode_prepared_insert_conflict(Value::Map(missing_width)).is_err());

        let mut unknown_field = match encode_prepared_insert_conflict(PreparedInsertConflict::Skip)
        {
            Value::Map(fields) => fields,
            _ => unreachable!(),
        };
        unknown_field.insert("unexpected".into(), Value::Null);
        assert!(decode_prepared_insert_conflict(Value::Map(unknown_field)).is_err());
    }

    #[test]
    fn prepared_mutation_action_codec_round_trips_every_action() {
        for expected in [
            PreparedMutationAction::Insert(PreparedDocumentInsert {
                table: "public.items".into(),
                doc_id: 29,
                document: document("id", 29),
                index_values: None,
                metadata: row_version(13),
            }),
            PreparedMutationAction::Rewrite(rewrite()),
            PreparedMutationAction::Delete(PreparedDocumentDelete {
                table: "public.items".into(),
                doc_id: 31,
                document: document("id", 31),
            }),
        ] {
            let actual =
                decode_prepared_mutation_action(encode_prepared_mutation_action(expected.clone()))
                    .unwrap();
            assert_eq!(actual, expected);
        }
    }
}
