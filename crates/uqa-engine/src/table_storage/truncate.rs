//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Clear table-owned storage state through the public Engine table API.

use crate::state::HeapReplacement;
use crate::table_storage::document_store_write_error;
use crate::{DocId, Engine, SQLError};
use uqa_sql::catalog::resolution::RelationKind;

impl Engine {
    pub fn truncate_table(&self, name: &str) -> Result<(), SQLError> {
        self.truncate_tables(std::slice::from_ref(&name.to_string()))
    }

    pub(crate) fn truncate_tables(&self, names: &[String]) -> Result<(), SQLError> {
        self.truncate_tables_with_identity(names, true)
    }

    pub(crate) fn truncate_tables_with_identity(
        &self,
        names: &[String],
        restart_identity: bool,
    ) -> Result<(), SQLError> {
        if self.transaction_depth() != 0 {
            return self.truncate_tables_inner(names, restart_identity);
        }
        if self.storage.backend.is_none() {
            return self.truncate_tables_inner(names, restart_identity);
        }
        self.begin_implicit_statement_transaction(false)?;
        match self.truncate_tables_inner(names, restart_identity) {
            Ok(()) => self.run_transaction_statement(uqa_sql::ast::TransactionStmt::Commit),
            Err(error) => {
                match self.run_transaction_statement(uqa_sql::ast::TransactionStmt::Rollback) {
                    Ok(()) => Err(error),
                    Err(rollback_error) => Err(SQLError::Internal(format!(
                        "TRUNCATE failed: {error}; rollback also failed: {rollback_error}"
                    ))),
                }
            }
        }
    }

    fn truncate_tables_inner(
        &self,
        names: &[String],
        restart_identity: bool,
    ) -> Result<(), SQLError> {
        self.prepare_serializable_transaction_snapshot()?;
        let mut ordered = Vec::new();
        let mut lock_order = std::collections::BTreeSet::new();
        for name in names {
            let Some((table_name, RelationKind::Table)) =
                self.try_resolve_visible_relation_kind(name)?
            else {
                return Err(SQLError::UnknownTable(name.clone()));
            };
            if lock_order.insert(table_name.clone()) {
                ordered.push(table_name);
            }
        }
        for table_name in &lock_order {
            self.lock_relation(
                table_name,
                crate::row_locks::RelationLockMode::AccessExclusive,
            )?;
        }
        if !ordered.is_empty() {
            self.prepare_explicit_transaction_writer()?;
        }
        for table_name in ordered {
            self.truncate_locked_table(&table_name, restart_identity)?;
        }
        self.publish_catalog_constraint_tuples()
    }

    /// Publish a fresh heap address space without reusing an issued document identity.
    pub(crate) fn replace_heap_generation(
        &self,
        name: &str,
        table: &crate::TableState,
        change: HeapReplacement,
    ) -> uqa_storage::StorageBackendResult<()> {
        let allocator = self.table_identifier_allocator(table)?;
        let retain = allocator.is_durable()
            && !matches!(
                change,
                HeapReplacement::Truncate {
                    restart_identity: true
                }
            );
        if retain {
            allocator.synchronize(&mut table.next_id.write())?;
        }
        uqa_execution::schema::indexes::diskann::replace_table_storage(
            &self.index_registry_context(),
            name,
            || {
                self.detach_heap_generation(table)?;
                let catalog =
                    self.storage.catalog.as_deref().filter(|_| {
                        table.persistence != uqa_sql::ast::RelationPersistence::Temporary
                    });
                let replacement =
                    table
                        .storage_generation
                        .read()
                        .replace(catalog, table.object_id(), change)?;
                *table.storage_generation.write() = replacement;
                self.try_save_table_schema(name, table)
            },
        )?;
        uqa_execution::maintenance::reindex::replace_table_storage(
            &self.index_registry_context(),
            name,
        )?;
        if retain {
            self.persist_next_id(name)?;
        }
        Ok(())
    }

    pub(crate) fn truncate_locked_table(
        &self,
        table_name: &str,
        restart_identity: bool,
    ) -> Result<(), SQLError> {
        let t = self.require_table(table_name)?;
        // Snapshot the doc id set before grabbing any write locks so
        // we do not deadlock against the read guard inside the loop.
        let ids: Vec<DocId> = t
            .document_store
            .read()
            .doc_ids()
            .map_err(|error| SQLError::Internal(format!("read document ids: {error}")))?;
        let removed_count = (ids.len() as u64).max(1);
        for doc_id in ids {
            t.document_store
                .write()
                .delete(doc_id)
                .map_err(|err| document_store_write_error(&err))?;
            uqa_execution::serializable::text::remove_document(
                self,
                table_name,
                t.columns.snapshot(),
                t.inverted_index.write().as_mut(),
                doc_id,
            )?;
            for idx in t
                .vector_indexes
                .write()
                .live_mut()
                .map_err(|error| {
                    uqa_execution::storage_errors::storage_error(
                        "write vector registrations",
                        &error,
                    )
                })?
                .values_mut()
            {
                idx.delete(doc_id).map_err(|error| {
                    SQLError::Internal(format!("delete indexed vector: {error}"))
                })?;
            }
            self.note_row_deleted(table_name, doc_id)?;
        }
        self.replace_heap_generation(
            table_name,
            &t,
            HeapReplacement::Truncate { restart_identity },
        )
        .map_err(|error| {
            uqa_execution::storage_errors::storage_error("replace TRUNCATE storage", &error)
        })?;
        if restart_identity {
            *t.next_id.write() = 1;
            self.persist_next_id(table_name).map_err(|error| {
                uqa_execution::mutation::errors::identifier_storage_error(
                    "persist TRUNCATE identity",
                    &error,
                )
            })?;
            let owned_sequences = self
                .sequence_names_owned_by_tables(&std::collections::BTreeSet::from([t.object_id()]))
                .map_err(|error| SQLError::Internal(format!("load owned sequences: {error}")))?;
            for sequence in owned_sequences {
                self.restart_owned_sequence(&sequence).map_err(|error| {
                    SQLError::Internal(format!("restart owned sequence `{sequence}`: {error}"))
                })?;
            }
        }
        self.value_indexes_truncate(table_name, &t)?;
        self.session.record_heap_change(
            &self.statistics.cumulative,
            &t,
            uqa_execution::cumulative::relations::HeapChange::Truncate,
        );
        self.mark_column_stats_dirty_by_count(table_name, &t, removed_count)
            .map_err(|err| SQLError::Internal(format!("invalidate column stats: {err}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::providers::Provider;

    #[rstest::rstest]
    #[case::memory(Provider::Memory)]
    #[case::sqlite_native(Provider::SQLiteNative)]
    #[case::sqlite_kv(Provider::SQLiteKeyValue)]
    #[case::redb(Provider::Redb)]
    fn heap_rollback_keeps_the_original_block_and_its_next_free_offset(
        #[case] provider: Provider,
        #[values(false, true)] savepoint: bool,
        #[values(
            "TRUNCATE located",
            "TRUNCATE located; INSERT INTO located VALUES(1,30)",
            "DROP TABLE located",
            "DROP TABLE located; CREATE TABLE located (id integer); INSERT INTO located VALUES (2)"
        )]
        replacement: &str,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let db = provider.open(&directory.path().join("blocks"));
        let sql = |text| db.sql(text, &[]).unwrap();
        sql(
            "CREATE TABLE located(id integer PRIMARY KEY, payload integer);
             INSERT INTO located VALUES (1,10)",
        );
        let position = || {
            db.get_query_document_metadata("located", 1)
                .unwrap()
                .unwrap()
                .tuple_location()
                .unwrap()
        };
        let first = position();
        sql("BEGIN");
        if savepoint {
            sql("SAVEPOINT original_heap");
        }
        sql("UPDATE located SET payload = 20");
        let attempted = position();
        assert_eq!(attempted.block(), first.block());
        assert_ne!(attempted, first);
        sql(replacement);
        if savepoint {
            sql("ROLLBACK TO original_heap; COMMIT");
        } else {
            sql("ROLLBACK");
        }
        assert_eq!(position(), first);
        sql("UPDATE located SET payload = 40");
        let after = position();
        assert_eq!(
            after.block(),
            first.block(),
            "{first:?} {attempted:?} {after:?}"
        );
        assert!(after.offset() > attempted.offset());
    }

    #[rstest::rstest]
    #[case::sqlite_native(Provider::SQLiteNative)]
    #[case::sqlite_kv(Provider::SQLiteKeyValue)]
    #[case::redb(Provider::Redb)]
    fn tuple_blocks_survive_nested_heap_rollbacks_without_becoming_shared(
        #[case] provider: Provider,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let writer = provider.open(&directory.path().join("blocks"));
        let update = |session: &crate::Engine| {
            session
                .sql("UPDATE located SET payload = payload + 1", &[])
                .unwrap();
            session
                .get_query_document_metadata("located", 1)
                .unwrap()
                .unwrap()
                .tuple_location()
                .unwrap()
        };
        writer
            .sql(
                "CREATE TABLE located(id integer PRIMARY KEY, payload integer);
                    INSERT INTO located VALUES (1,10); BEGIN; SAVEPOINT original",
                &[],
            )
            .unwrap();
        let initial = update(&writer);
        writer
            .sql(
                "TRUNCATE located; INSERT INTO located VALUES (1,20);
                    DROP TABLE located; ROLLBACK TO original",
                &[],
            )
            .unwrap();
        let second = update(&writer);
        assert_eq!(second.block(), initial.block());
        assert!(second.offset() > initial.offset());
        writer
            .sql("DROP TABLE located; ROLLBACK TO original; COMMIT", &[])
            .unwrap();
        let peer = writer.new_session().unwrap();
        peer.sql("BEGIN", &[]).unwrap();
        let other = update(&peer);
        assert_ne!(other.block(), second.block());
        let counts = peer
            .sql(
                "SELECT pg_stat_get_xact_tuples_hot_updated('located'::regclass) AS hot,
                    pg_stat_get_xact_tuples_newpage_updated('located'::regclass) AS moved",
                &[],
            )
            .unwrap();
        assert_eq!(counts.rows[0]["hot"], uqa_core::Value::Int(0));
        assert_eq!(counts.rows[0]["moved"], uqa_core::Value::Int(1));
        peer.sql("COMMIT", &[]).unwrap();
        let last = update(&writer);
        assert_eq!(last.block(), initial.block());
        assert!(last.offset() > second.offset());
    }
}
