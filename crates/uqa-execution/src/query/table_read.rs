//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read-only access retained by physical table sources.

use parking_lot::RwLockReadGuard;
use uqa_core::{DocId, Value};
use uqa_sql::ast::ColumnDef;
use uqa_storage::document_store::DocumentStore;

/// A direct table read retains the same identity-checked access-share lock as a SQL source. The caller supplies its selected catalog and data handle; binding and wait revalidation stay in execution.
pub fn bind_direct_table_read<T>(
    session: &dyn crate::row_locks::binding::RelationLockSession,
    resolve: impl FnMut() -> Result<
        Option<crate::row_locks::binding::RelationBinding<T>>,
        uqa_sql::SQLError,
    >,
) -> Result<Option<crate::row_locks::binding::RelationBinding<T>>, uqa_sql::SQLError> {
    crate::row_locks::binding::bind_relation(
        session,
        crate::row_locks::RelationLockMode::AccessShare,
        false,
        resolve,
        |_| Ok(()),
    )
}

/// Only column definitions, shared document reads and the stored values that indexes hold are exposed. A scan cannot mutate catalog state, obtain an engine, or acquire a storage write guard.
pub trait TableRead: Send + Sync {
    /// Physical ownership of a heap or its primary key, when the selected table is catalog-backed.
    fn statistics_owner(
        &self,
        _source: &crate::cumulative::access::ScanSource,
    ) -> Option<uqa_core::catalog_identity::CatalogObjectIdentity> {
        None
    }
    fn column_definitions(&self) -> Vec<ColumnDef>;
    fn read_documents(&self) -> RwLockReadGuard<'_, uqa_storage::StorageHandle<dyn DocumentStore>>;
    /// Exact length of this table's selected document generation. A provider
    /// can retain the count while its snapshot or row-write contract permits.
    fn visible_document_count(&self) -> Result<usize, uqa_sql::SQLError> {
        self.read_documents().len().map_err(|error| {
            crate::storage_errors::storage_error("count visible documents", &error)
        })
    }

    /// Read the physical header of the selected version, which can change while its row values remain visible in a snapshot. An immutable source already carries its observed header.
    fn observe_tuple_header(
        &self,
        metadata: uqa_storage::DocumentMetadata,
        _control: &uqa_storage::read_control::StorageReadControl,
    ) -> Result<uqa_storage::DocumentMetadata, uqa_sql::SQLError> {
        Ok(metadata)
    }
    /// Whether the table's single integer primary key, if it has one, names its rows' identities: every row whose key lies below `KEY_IDENTITY_LIMIT` has the identity equal to its key, and no other row has an identity below the limit. A table that does not keep this resolves its keys through the key's index.
    fn maps_integer_keys(&self) -> bool;

    /// Visit `fields` of the rows `ids` from index entries alone, in `ids` order and as a document store's point projection reports them: each row, whether it exists, and its values when it does, while `visitor` returns true. Returns the rows visited, or `None` without visiting when the indexes do not hold every field. `visitor` runs while the index entries are lent and must not call back into the engine.
    fn for_each_indexed_fields(
        &self,
        ids: &[DocId],
        fields: &[&str],
        control: &uqa_storage::read_control::StorageReadControl,
        visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) -> Result<Option<usize>, uqa_sql::SQLError> {
        let _ = (ids, fields, control, visitor);
        Ok(None)
    }
}

/// The chosen transaction snapshot supplies a table generation and the command's row overlay separately.
pub trait QueryTableAccess:
    super::indexed_filter::QueryIndexRead + super::generated::GeneratedColumnCatalog
{
    fn scan_statistics(
        &self,
        table: &dyn TableRead,
        source: crate::cumulative::access::ScanSource,
    ) -> Result<crate::cumulative::access::RelationScan, uqa_sql::SQLError>;

    fn index_read_control(
        &self,
    ) -> Result<uqa_storage::read_control::StorageReadControl, uqa_sql::SQLError>;

    fn serializable_read(
        &self,
        name: &str,
    ) -> Result<Option<crate::serializable::SerializableRelationRead>, uqa_sql::SQLError>;

    fn table(&self, name: &str) -> Result<std::sync::Arc<dyn TableRead>, uqa_sql::SQLError>;

    /// Resolve the selected explicit index or the owner of a shared field lookup.
    fn index_projection(
        &self,
        table: &str,
        definition: &crate::catalog::CatalogTableSnapshot,
        index: ScanIndex<'_>,
        fields: &[String],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<IndexProjection>, uqa_sql::SQLError>;
    /// Whether the indexes of `table`, the handle [`Self::table`] returned for `name`, hold `fields` for every row, loading or building what the catalog provides. An index-only read then projects those fields without reading a document.
    fn index_holds_fields(
        &self,
        name: &str,
        table: &std::sync::Arc<dyn TableRead>,
        fields: &[String],
    ) -> Result<bool, uqa_sql::SQLError> {
        let _ = (name, table, fields);
        Ok(false)
    }
    /// An estimate of the rows a read of the table sees, which costs no work in the number of changes it merges; scans size their output by it.
    fn table_row_estimate(&self, name: &str) -> Result<u64, uqa_sql::SQLError>;
}

/// Catalog facts about the exact index selected for this scan.
pub struct IndexProjection {
    pub name: uqa_core::memory::Produced<String>,
    pub covers: bool,
    /// Physical key and INCLUDE columns in index order. A scan may read a
    /// complete index tuple even if the caller only needs a row count.
    pub columns: uqa_core::memory::Produced<Vec<String>>,
}

/// An optimizer-selected index identifies one binding. A plain field probe
/// uses the same physical owner as cumulative access accounting.
#[derive(Clone, Copy)]
pub enum ScanIndex<'a> {
    Owner(uqa_core::catalog_identity::CatalogObjectIdentity),
    Catalog(&'a str),
    Field(&'a str),
}

pub(in crate::query) fn can_project_index(
    reads: &dyn QueryTableAccess,
    table: &str,
    state: &std::sync::Arc<dyn TableRead>,
    fields: &[String],
    locking: bool,
) -> Result<bool, uqa_sql::SQLError> {
    // A recheck pin can only be installed on a read with a lock origin.
    Ok(!locking && reads.index_holds_fields(table, state, fields)?)
}

/// Physical fields required at a single-column probe. The cost model, EXPLAIN
/// and the deferred reader use the selected declaration and the same read scope.
pub(in crate::query) fn field_projection<S: Clone>(
    reads: &dyn QueryTableAccess,
    table: &str,
    definition: &crate::catalog::CatalogTableSnapshot,
    key: &str,
    fields: &[String],
    scope: &super::CTEScope<S>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<(IndexProjection, bool)>, uqa_sql::SQLError> {
    let Some(index) =
        reads.index_projection(table, definition, ScanIndex::Field(key), fields, control)?
    else {
        return Ok(None);
    };
    let covered = index.covers
        && !scope
            .tuple_header_projection
            .for_columns(fields, &definition.columns)
            .retains_header()
        && !(scope.reads_command_overlay()
            && reads
                .command_overlay_changes(table)?
                .is_some_and(|changes| changes.has_changes()))
        && can_project_index(
            reads,
            table,
            &reads.table(table)?,
            fields,
            scope.lock_identities.emit,
        )?;
    Ok(Some((index, covered)))
}
