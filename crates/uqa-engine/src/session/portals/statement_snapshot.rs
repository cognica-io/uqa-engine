//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable read data shared by the commands and query of one SQL statement.

use super::{
    Engine, SQLError, SessionPortalCatalogSnapshot, SessionPortalTableDependencies,
    SessionPortalTableSnapshots,
};

/// Detached table readers and the transaction horizon selected with their data.
pub(crate) struct RetainedStatementTables {
    tables: crate::state::TableRegistryMap,
    pub(crate) horizon: std::sync::Arc<crate::row_locks::RegisteredTransactionSnapshot>,
}

impl std::ops::Deref for RetainedStatementTables {
    type Target = crate::state::TableRegistryMap;

    fn deref(&self) -> &Self::Target {
        &self.tables
    }
}

/// Frozen table and catalog handles with no session, transaction, or mutation capability.
#[derive(Clone)]
pub(crate) struct StatementReadSnapshot {
    pub(super) tables: SessionPortalTableSnapshots,
    pub(super) catalog: SessionPortalCatalogSnapshot,
    pub(super) transaction_origin: u64,
}

impl Engine {
    /// Capture the relation and catalog state visible at the start of a SQL statement. A `BEFORE STATEMENT` trigger executes inside the statement's transaction and may therefore change the live engine before the statement evaluates its source query. `PostgreSQL` keeps those changes outside the statement snapshot, so the remaining query work must read through an immutable query engine while trigger and row effects continue to use the live engine.
    pub(crate) fn capture_statement_read_snapshot(
        &self,
    ) -> Result<StatementReadSnapshot, SQLError> {
        self.capture_query_read_snapshot(&SessionPortalTableDependencies::all())
    }

    pub(crate) fn capture_query_read_snapshot(
        &self,
        dependencies: &SessionPortalTableDependencies,
    ) -> Result<StatementReadSnapshot, SQLError> {
        let snapshot_gate = self
            .row_locks
            .begin_change_snapshot(&self.runtime.cancellation)?;
        let table_sources = {
            let stack = self.session.transactions.lock();
            let fixed_snapshot = stack
                .first()
                .and_then(|frame| frame.fixed_snapshot.as_ref());
            self.capture_session_portal_table_sources(fixed_snapshot, dependencies)
        };
        let transaction_overlay =
            self.capture_session_portal_transaction_overlay(&table_sources)?;
        snapshot_gate.baseline()?;
        let horizon = self.activate_statement_snapshot()?.retain();
        drop(snapshot_gate);
        let table_snapshots =
            self.detach_session_portal_table_snapshots(table_sources, transaction_overlay)?;
        let catalog_snapshot = self.capture_session_portal_catalog_snapshot(dependencies)?;
        Ok(StatementReadSnapshot {
            tables: std::sync::Arc::new(RetainedStatementTables {
                tables: table_snapshots,
                horizon,
            }),
            catalog: catalog_snapshot,
            transaction_origin: self.allocate_session_portal_transaction_origin(),
        })
    }

    pub(crate) fn statement_read_snapshot_engine(
        &self,
        snapshot: &StatementReadSnapshot,
    ) -> Engine {
        self.session_portal_worker_engine(
            std::sync::Arc::clone(&snapshot.tables),
            snapshot.catalog.views.clone(),
            snapshot.catalog.sql_user_functions.clone(),
            std::sync::Arc::clone(&snapshot.catalog),
            snapshot.transaction_origin,
        )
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
    fn retained_sql_and_cursor_read_the_captured_view_after_session_close(
        #[case] provider: Provider,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let source = provider.open(&directory.path().join("statement.db"));
        source.sql("CREATE TABLE items(v integer); INSERT INTO items VALUES (7); CREATE VIEW saved AS SELECT v FROM items", &[]).unwrap();
        let snapshot = source.capture_statement_read_snapshot().unwrap();
        let horizon = std::sync::Arc::downgrade(&snapshot.tables.horizon);
        let reader = source.statement_read_snapshot_engine(&snapshot);
        let query = "SELECT v FROM saved";
        source.sql("UPDATE items SET v = 15; CREATE OR REPLACE VIEW saved AS SELECT v + 1 AS v FROM items", &[]).unwrap();
        assert_eq!(
            source.sql(query, &[]).unwrap().value_at(0, 0),
            Some(&Value::Int(16))
        );
        source.close().unwrap();
        drop((source, snapshot));

        let nested = reader.capture_statement_read_snapshot().unwrap();
        assert!(horizon.ptr_eq(&std::sync::Arc::downgrade(&nested.tables.horizon)));
        let nested_reader = reader.statement_read_snapshot_engine(&nested);
        assert_eq!(
            reader.sql(query, &[]).unwrap().value_at(0, 0),
            Some(&Value::Int(7))
        );
        drop((reader, nested));
        let mut cursor = nested_reader.sql_cursor(query, &[]).unwrap();
        let batch = cursor.next().unwrap().unwrap();
        assert_eq!(batch.columns()[0].values, [Value::Int(7)]);
        assert!(cursor.next().is_none());
        drop((cursor, nested_reader));
        assert!(horizon.upgrade().is_none());
    }
}
