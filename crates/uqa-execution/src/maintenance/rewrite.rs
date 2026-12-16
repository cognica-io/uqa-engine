//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Copy a retained heap, install the replacement and rebuild its indexes in the same maintenance transaction.

use super::{
    cluster,
    scan::{HeapBlockVisits, ROW_BATCH},
    VacuumContext, VacuumTable,
};
use crate::{
    catalog::activity::CommandProgress,
    mutation::{
        constraints::index_keys::{index_key_values, IndexExpressionContext},
        publication::DocumentVectors,
    },
    schema::indexes::IndexBuildKeys,
    storage_errors::catalog_read_error,
};
use uqa_core::DocId;
use uqa_sql::{
    ast::RelationPersistence,
    catalog::backend_progress::{
        cluster::{Command, Parameter, Phase},
        ProgressCommand,
    },
};
use uqa_storage::{
    read_control::StorageReadControl, StorageBackendError, StorageBackendResult, StoredDocument,
};

pub fn begin(command: Command, relation: u32) -> CommandProgress {
    let mut report = CommandProgress::new(ProgressCommand::Cluster, relation);
    report.parameters[Parameter::Command as usize] = command as i64;
    report.parameters[Parameter::Phase as usize] = Phase::Initializing as i64;
    report
}

pub enum Progress {
    Scan(i64),
    Copied {
        rows: i64,
        written: i64,
        blocks: i64,
    },
    Written(i64),
    Phase(Phase),
    IndexRebuilt,
}

impl Progress {
    pub fn publish(self, report: &mut CommandProgress) {
        let fields = &mut report.parameters;
        match self {
            Self::Scan(blocks) => {
                fields[Parameter::Phase as usize] = Phase::SequentialScan as i64;
                fields[Parameter::BlocksTotal as usize] = blocks;
            }
            Self::Copied {
                rows,
                written,
                blocks,
            } => {
                fields[Parameter::TuplesScanned as usize] = rows;
                fields[Parameter::TuplesWritten as usize] = written;
                fields[Parameter::BlocksScanned as usize] = blocks;
            }
            Self::Written(rows) => fields[Parameter::TuplesWritten as usize] = rows,
            Self::Phase(phase) => fields[Parameter::Phase as usize] = phase as i64,
            Self::IndexRebuilt => fields[Parameter::IndexesRebuilt as usize] += 1,
        }
    }
}

struct HeapTuple {
    id: DocId,
    document: StoredDocument,
    vectors: DocumentVectors,
    rank: usize,
}

// A provider snapshot may share the writer connection. Finish the copy before replacing its source.
fn copy_heap(
    table: &dyn VacuumTable,
    name: &str,
    blocks: i64,
    reads: &StorageReadControl,
    preserve_order: bool,
    report: &impl Fn(Progress),
) -> StorageBackendResult<Vec<HeapTuple>> {
    report(Progress::Scan(blocks));
    let store = table.documents();
    let mut visited = HeapBlockVisits::new(blocks, reads.production_control());
    let mut rows = Vec::new();
    let mut after = None;
    let mut scanned = 0;
    let mut count = 0;
    loop {
        reads.check()?;
        let ids = store.next_doc_ids(after, ROW_BATCH)?;
        let Some(&last) = ids.last() else { break };
        after = Some(last);
        let mut documents = store.get_stored_many(&ids)?;
        if let Some(n) = visited.observe(&ids, |id| {
            Ok(documents
                .get(&id)
                .and_then(|row| row.metadata().tuple_location()))
        })? {
            scanned = n;
        }
        for id in ids {
            let document = documents.remove(&id).ok_or_else(|| {
                StorageBackendError::Other(format!(
                    "relation `{name}` listed document {id} but did not return it"
                ))
            })?;
            let vectors = table
                .document_vectors(document.fields())
                .map_err(|error| catalog_read_error("copy heap vectors", error))?;
            rows.push(HeapTuple {
                id,
                document,
                vectors,
                rank: 0,
            });
            count += 1;
        }
        report(Progress::Copied {
            rows: count,
            written: if preserve_order { count } else { 0 },
            blocks: scanned,
        });
    }
    report(Progress::Copied {
        rows: count,
        written: if preserve_order { count } else { 0 },
        blocks,
    });
    Ok(rows)
}

pub fn rewrite_heap(
    context: &VacuumContext<'_>,
    name: &str,
    blocks: i64,
    reads: &StorageReadControl,
    order: Option<(&cluster::Index, IndexExpressionContext<'_>)>,
    report: impl Fn(Progress),
) -> StorageBackendResult<()> {
    let table = context
        .relations
        .require_table(name)
        .map_err(|error| catalog_read_error("resolve rewrite relation", error))?;
    let stats = table.statistics();
    let mut documents = copy_heap(
        table.as_ref(),
        name,
        blocks,
        reads,
        order.is_none(),
        &report,
    )?;
    // Equal SQL keys keep their old heap order. Document IDs remain stable when their physical positions change.
    documents.sort_unstable_by_key(|row| (row.document.metadata().tuple_location(), row.id));
    if let Some((index, expressions)) = order {
        report(Progress::Phase(Phase::SortTuples));
        let mut sort = || -> Result<_, uqa_sql::SQLError> {
            let mut keys = IndexBuildKeys::for_index(
                expressions,
                &index.relation.name,
                name,
                index.keys.iter().map(uqa_sql::ast::IndexKey::column),
                &index.definition.key_types,
                &index.definition.column_order,
                reads,
            )?;
            for row in &documents {
                expressions.control.check()?;
                keys.push(index_key_values(
                    expressions,
                    name,
                    &index.keys,
                    row.document.fields(),
                )?)?;
            }
            let mut rank = 0;
            keys.visit_order(
                &index.definition.column_order,
                expressions.values,
                |position| {
                    expressions.control.check()?;
                    documents[position].rank = rank;
                    rank += 1;
                    Ok(())
                },
            )
        };
        sort().map_err(|error| catalog_read_error("order clustered heap", error))?;
        report(Progress::Phase(Phase::WriteHeap));
        for position in 0..documents.len() {
            reads.check()?;
            while documents[position].rank != position {
                let destination = documents[position].rank;
                documents.swap(position, destination);
            }
            report(Progress::Written(i64::try_from(position + 1).map_err(
                |error| StorageBackendError::backend("clustered tuple count", error),
            )?));
        }
    }
    report(Progress::Phase(Phase::SwapFiles));
    table.replace_heap(name)?;
    table.clear_text_index()?;
    for index in table.vector_indexes().live_mut()?.values_mut() {
        index.clear()?;
    }
    context.storage.clear_btree_indexes(name)?;
    table.clear_value_indexes()?;
    let rows = u64::try_from(documents.len())
        .map_err(|error| StorageBackendError::backend("rewritten relation population", error))?;
    for HeapTuple {
        id,
        document,
        vectors,
        ..
    } in documents
    {
        reads.check()?;
        table
            .restore_document(name, id, document, vectors)
            .map_err(|error| catalog_read_error("install rewritten row", error))?;
    }
    report(Progress::Phase(Phase::RebuildIndex));
    table.rebuild_indexes(name, &mut || {
        reads.check()?;
        report(Progress::IndexRebuilt);
        Ok(())
    })?;
    report(Progress::Phase(Phase::FinalCleanup));
    reads.check()?;
    stats.restore();
    if stats.loaded() && !stats.dirty() && table.persistence() != RelationPersistence::Temporary {
        stats.persist(name)?;
    }
    table.publish_rewrite(name, rows)
}
