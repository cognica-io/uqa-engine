//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The persistent transaction and its commit preconditions travel together.
//! The memory store owns physical rows directly and uses its native tuple codec.

mod tables;
use super::{Engine, Outcome, SQLError, TransactionFrame};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, sync::Arc};
use uqa_execution::cumulative::relations::RelationWrites;
use uqa_execution::row_locks::{PendingRowChangeKind, PreparedParticipant};
use uqa_storage::{
    two_phase::{self, RecordSet, TupleImage},
    StorageBackendError, StorageBackendResult,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PreparedImage {
    participant: Arc<PreparedParticipant>,
    writes: Effects,
    statistics: RelationWrites,
    #[serde(default)]
    maintenance: Vec<crate::statistics::StatisticsDelta>,
}

#[derive(Serialize, Deserialize)]
enum Effects {
    Persistent(Option<RecordSet>),
    Memory {
        tables: tables::Changes,
        catalogs: Box<crate::state::PreparedCatalogs>,
        tuples: Vec<Tuple>,
    },
}

#[derive(Serialize, Deserialize)]
struct Tuple {
    table: String,
    doc_id: uqa_core::DocId,
    value: Option<TupleImage>,
}

fn storage(error: &StorageBackendError) -> SQLError {
    uqa_execution::storage_errors::storage_error("prepared transaction", error)
}

fn inconsistent() -> StorageBackendError {
    StorageBackendError::Other("inconsistent prepared transaction record".into())
}

impl PreparedImage {
    pub(super) fn publish(
        engine: &Engine,
        participant: &Arc<PreparedParticipant>,
        frame: &TransactionFrame,
    ) -> Result<(), SQLError> {
        let gid = &participant.header.global_id;
        let writes = if let Some(backend) = engine.storage.backend.as_ref() {
            let records = if backend.in_transaction() {
                Some(
                    backend
                        .two_phase_session()
                        .ok_or_else(|| storage(&inconsistent()))?
                        .capture_prepared_records()
                        .map_err(|error| storage(&error))?,
                )
            } else {
                None
            };
            Effects::Persistent(records)
        } else {
            let mut keys = BTreeSet::new();
            let tables = tables::Changes::capture(engine, frame, &mut keys)
                .map_err(|error| storage(&error))?;
            let mut catalogs = Box::<crate::state::PreparedCatalogs>::default();
            if let Some(before) = frame.data_snapshot.as_ref() {
                let control = engine.query_retention_control()?;
                *catalogs = crate::state::PreparedCatalogs::capture(
                    &before.data.durable,
                    &engine.durable,
                    &control,
                )?;
            }
            Effects::Memory {
                tables,
                catalogs,

                tuples: Self::tuples(engine, frame, keys)?,
            }
        };
        let image = Self {
            participant: Arc::clone(participant),
            writes,
            statistics: frame.relation_writes.clone(),
            maintenance: crate::statistics::StatisticsDelta::capture(
                engine,
                &frame.statistics_changes,
            ),
        };
        let encoded = serde_json::to_string(&image).map_err(|error| storage(&error.into()))?;
        if let Some(backend) = engine.storage.backend.as_ref() {
            let session = backend
                .open_session_with_cancellation(&engine.runtime.cancellation)
                .map_err(|error| storage(&error))?;
            two_phase::publish(session.catalog.as_ref(), gid, &encoded)
                .map_err(|error| storage(&error))
        } else {
            engine
                .storage
                .memory_prepared
                .as_ref()
                .expect("memory journal")
                .write()
                .insert(gid, encoded)
                .map_err(|error| storage(&error))
        }
    }

    fn tuples(
        engine: &Engine,
        frame: &TransactionFrame,
        mut keys: BTreeSet<(Arc<str>, uqa_core::DocId)>,
    ) -> Result<Vec<Tuple>, SQLError> {
        for change in &frame.row_changes {
            let mut add = |key: crate::row_locks::RowLockKey| {
                keys.insert((engine.row_locks.table_name(key.table), key.doc_id));
            };
            add(change.pending.key);
            if let PendingRowChangeKind::Rewrite(successor) = change.pending.kind {
                add(successor);
            }
        }
        let mut tuples = Vec::with_capacity(keys.len());
        for (name, doc_id) in keys {
            // A relation dropped in this transaction has no surviving tuple effects.
            let Some(table) = engine.try_table(&name).map_err(|error| storage(&error))? else {
                continue;
            };
            let value = table
                .document_store
                .read()
                .get_stored(doc_id)
                .map_err(|error| storage(&error))?
                .as_ref()
                .map(TupleImage::capture)
                .transpose()
                .map_err(|error| storage(&error))?;
            tuples.push(Tuple {
                table: name.to_string(),
                doc_id,
                value,
            });
        }
        Ok(tuples)
    }

    fn read(gid: &str, encoded: &str) -> StorageBackendResult<Self> {
        let image: Self = serde_json::from_str(encoded)?;
        if image.participant.header.global_id != gid {
            return Err(inconsistent());
        }
        Ok(image)
    }

    fn verify(participant: &PreparedParticipant, encoded: &str) -> StorageBackendResult<Self> {
        let image = Self::read(&participant.header.global_id, encoded)?;
        if image.participant.header != participant.header {
            return Err(inconsistent());
        }
        Ok(image)
    }

    pub(super) fn resolve(
        engine: &Engine,
        participant: &PreparedParticipant,
        outcome: Outcome,
    ) -> Result<(), SQLError> {
        let gid = &participant.header.global_id;
        let statistics = if let Some(backend) = engine.storage.backend.as_ref() {
            let catalog = engine
                .storage
                .catalog
                .as_deref()
                .expect("paired storage session");
            let (writes, schedule) = engine.transaction(|engine| {
                engine.prepare_explicit_transaction_writer()?;
                two_phase::consume(catalog, gid, |encoded| {
                    let image = Self::verify(participant, encoded)?;
                    let Effects::Persistent(records) = image.writes else {
                        return Err(inconsistent());
                    };
                    let mut schedule = false;
                    if let (Outcome::Commit, Some(records)) = (outcome, records) {
                        backend
                            .two_phase_session()
                            .ok_or_else(inconsistent)?
                            .stage_prepared_records(&records)?;
                        let now = crate::statistics::now_ms();
                        for delta in image.maintenance {
                            schedule |= delta.publish(catalog, now)?;
                        }
                    }
                    Ok((image.statistics, schedule))
                })
                .map_err(|error| storage(&error))
            })?;
            if schedule {
                engine.start_automatic_statistics();
            }
            writes
        } else {
            let journal = engine
                .storage
                .memory_prepared
                .as_ref()
                .expect("memory journal");
            let ((tables, catalogs, tuples, statistics), next) = journal
                .read()
                .take(gid, |encoded| {
                    let image = Self::verify(participant, encoded)?;
                    let Effects::Memory {
                        tables,
                        catalogs,

                        tuples,
                    } = image.writes
                    else {
                        return Err(inconsistent());
                    };
                    Ok((tables, catalogs, tuples, image.statistics))
                })
                .map_err(|error| storage(&error))?;
            if outcome == Outcome::Commit {
                engine.transaction(|engine| {
                    engine.prepare_explicit_transaction_writer()?;
                    catalogs.apply(&engine.durable, &engine.query_retention_control()?)?;

                    tables.install(engine).map_err(|error| storage(&error))?;
                    for tuple in tuples {
                        match tuple.value {
                            Some(value) => engine.rewrite_prepared_document(
                                &tuple.table,
                                tuple.doc_id,
                                value.decode().map_err(|error| storage(&error))?.into(),
                                true,
                            )?,
                            None => {
                                engine.delete_prepared_document(
                                    &tuple.table,
                                    tuple.doc_id,
                                    true,
                                )?;
                            }
                        }
                    }
                    Ok(())
                })?;
            }
            *journal.write() = next;
            statistics
        };
        // Pending heap activity stays with the prepared transaction. Report
        // attempted writes once, with the population effect of its final outcome.
        let session = &engine.session.cumulative;
        let database = &engine.statistics.cumulative;
        match outcome {
            Outcome::Commit => statistics.commit(session, database),
            Outcome::Rollback => statistics.abort(session, database),
        }
        Ok(())
    }

    pub(super) fn recovery(engine: &Engine) -> Result<Vec<Arc<PreparedParticipant>>, SQLError> {
        Self::directory(
            engine.storage.catalog.as_deref(),
            engine.storage.memory_prepared.as_deref(),
        )
    }

    fn directory(
        catalog: Option<&dyn uqa_storage::CatalogFacade>,
        memory: Option<&parking_lot::RwLock<two_phase::MemoryJournal>>,
    ) -> Result<Vec<Arc<PreparedParticipant>>, SQLError> {
        let mut pending = Vec::new();
        let mut visit = |gid: &str, encoded: &str| {
            pending.push(Self::read(gid, encoded)?.participant);
            Ok(())
        };
        if let Some(catalog) = catalog {
            two_phase::visit(catalog, &mut visit).map_err(|error| storage(&error))?;
        } else {
            memory
                .expect("memory journal")
                .read()
                .visit(visit)
                .map_err(|error| storage(&error))?;
        }
        Ok(pending)
    }

    pub(super) fn committed_reader(
        engine: &Engine,
    ) -> Result<uqa_execution::row_locks::PreparedReader, SQLError> {
        let session = engine
            .storage
            .backend
            .as_ref()
            .ok_or_else(|| storage(&inconsistent()))?
            .open_session()
            .map_err(|error| storage(&error))?;
        Ok(Box::new(move || {
            Self::directory(Some(session.catalog.as_ref()), None)
        }))
    }
}
