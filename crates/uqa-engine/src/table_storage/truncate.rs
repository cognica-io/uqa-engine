//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Clear table-owned storage state through the public Engine table API.

use crate::state::HeapReplacement;
use crate::{Engine, SQLError};
use uqa_execution::storage_errors::storage_error;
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
                self.detach_heap_generation(table, Some(change))?;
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
                self.replace_heap_sample(name, table)?;
                if matches!(change, HeapReplacement::Truncate { .. }) {
                    self.try_save_table_schema_candidate(
                        name,
                        table,
                        &table.columns.snapshot(),
                        &table.declared_constraints(Some(*table.columns_declared.read())),
                        &table.security(),
                        uqa_execution::catalog::definition_revision::TablePublicationKind::Truncate,
                    )
                } else {
                    self.try_save_table_schema(name, table)
                }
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
        uqa_execution::serializable::observe_relation_write(self, table_name)?;
        // The new row generation invalidates all old tuple identities together. No
        // row survives into it, even if RESTART IDENTITY reuses a document ID.
        let generation_owned = t.persistence != uqa_sql::ast::RelationPersistence::Temporary
            && self
                .storage
                .catalog
                .as_ref()
                .is_some_and(|catalog| catalog.generation_owned_heap());
        if !generation_owned {
            t.document_store
                .write()
                .clear()
                .map_err(|error| storage_error("truncate documents", &error))?;
            t.inverted_index
                .write()
                .clear()
                .map_err(|error| storage_error("truncate text index", &error))?;
        }
        for index in t
            .vector_indexes
            .write()
            .live_mut()
            .map_err(|error| storage_error("write vector registrations", &error))?
            .values_mut()
        {
            index
                .clear()
                .map_err(|error| storage_error("truncate vector index", &error))?;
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
        self.mark_column_stats_dirty(table_name, &t)
            .map_err(|err| SQLError::Internal(format!("invalidate column stats: {err}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::providers::Provider;
    use uqa_core::Value;

    #[rstest::rstest]
    #[case::memory(Provider::Memory)]
    #[case::sqlite_native(Provider::SQLiteNative)]
    #[case::sqlite_kv(Provider::SQLiteKeyValue)]
    #[case::redb(Provider::Redb)]
    fn truncate_resets_postings_and_preserves_the_text_index(#[case] provider: Provider) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("text-generation");
        let db = provider.open(&path);
        let matches = |engine: &crate::Engine, term: &str| {
            engine
                .sql(
                    "SELECT id FROM docs WHERE text_match(body, $1)",
                    &[uqa_sql::SQLParam::Scalar(Value::Str(term.into()))],
                )
                .unwrap()
                .rows
                .len()
        };
        db.sql(
            "CREATE TABLE docs(id integer PRIMARY KEY, body text);
                CREATE INDEX body_idx ON docs USING gin(body);
                INSERT INTO docs VALUES (1, 'orchard apple')",
            &[],
        )
        .unwrap();
        assert_eq!(matches(&db, "orchard"), 1);
        db.sql(
            "BEGIN; TRUNCATE docs RESTART IDENTITY;
                INSERT INTO docs VALUES (1, 'winter forest'); ROLLBACK",
            &[],
        )
        .unwrap();
        assert_eq!(matches(&db, "orchard"), 1);
        assert_eq!(matches(&db, "winter"), 0);
        db.sql(
            "TRUNCATE docs RESTART IDENTITY;
                INSERT INTO docs VALUES (1, 'winter forest')",
            &[],
        )
        .unwrap();
        let check = |engine: &crate::Engine| {
            assert_eq!(matches(engine, "orchard"), 0);
            assert_eq!(matches(engine, "winter"), 1);
        };
        check(&db);
        if !matches!(provider, Provider::Memory) {
            drop(db);
            let db = provider.open(&path);
            db.sql("VACUUM", &[]).unwrap();
            check(&db);
        }
    }

    #[rstest::rstest]
    #[case::memory(Provider::Memory)]
    #[case::sqlite_native(Provider::SQLiteNative)]
    #[case::sqlite_kv(Provider::SQLiteKeyValue)]
    #[case::redb(Provider::Redb)]
    fn generation_changes_isolate_index_keys_across_truncate_rename_and_reopen(
        #[case] provider: Provider,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("generations");
        let db = provider.open(&path);
        let sql = |text| db.sql(text, &[]).unwrap();
        sql(
            "CREATE TABLE first_heap (k INTEGER PRIMARY KEY, payload INTEGER);
            CREATE INDEX lookup_payload ON first_heap (payload);
            INSERT INTO first_heap VALUES (1,44),(2,55);
            BEGIN;
            UPDATE first_heap SET payload=11 WHERE k=1;
            ALTER TABLE first_heap RENAME TO second_heap;
            TRUNCATE second_heap RESTART IDENTITY;
            INSERT INTO second_heap VALUES (2,44);
            COMMIT",
        );
        assert_eq!(
            sql("SELECT k FROM second_heap WHERE payload=44").rows[0]["k"],
            Value::Int(2)
        );
        sql("ALTER TABLE second_heap RENAME TO first_heap;
            BEGIN;
            TRUNCATE first_heap;
            INSERT INTO first_heap VALUES (5,44);
            TRUNCATE first_heap RESTART IDENTITY;
            INSERT INTO first_heap VALUES (6,44);
            COMMIT");
        assert_eq!(
            sql("SELECT count(*) AS n FROM first_heap").rows[0]["n"],
            Value::Int(1)
        );
        sql("TRUNCATE first_heap RESTART IDENTITY;
            INSERT INTO first_heap VALUES (7,55)");
        let check = |engine: &crate::Engine| {
            let rows = engine
                .sql("SELECT k FROM first_heap WHERE payload=55", &[])
                .unwrap()
                .rows;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["k"], Value::Int(7));
            assert!(engine
                .sql("SELECT k FROM first_heap WHERE payload=44", &[])
                .unwrap()
                .rows
                .is_empty());
        };
        check(&db);
        if !matches!(provider, Provider::Memory) {
            drop(db);
            let db = provider.open(&path);
            check(&db);
            db.sql("VACUUM", &[]).unwrap();
            check(&db);
        }
    }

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
