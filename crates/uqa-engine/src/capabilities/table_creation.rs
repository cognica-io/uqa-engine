//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind table creation to active query generations and schema publication state.
use crate::{session::StatementReadSnapshot, Engine};
use uqa_core::DocId;
use uqa_execution::mutation::publication::DocumentVectors;
use uqa_execution::query::CTEScope;
use uqa_execution::schema::ctas::{
    entry::{TableAsTransactions, TableAsWrite},
    CreateTableAsContext, TableAsNamespace, TableAsPublication, TableAsQuerySource,
};
use uqa_execution::schema::table_creation::entry::{TableCreationTransactions, TableCreationWrite};
use uqa_sql::catalog::errors::storage_error;
use uqa_sql::{
    ast::{ColumnDef, OnCommitAction, RelationPersistence},
    plan::QueryPlan,
    SQLError, SQLParam, SQLResult,
};
use uqa_storage::document_store::Document;
impl Engine {
    pub(crate) fn create_table_as_context<'a>(
        &'a self,
        analysis_scope: &'a CTEScope<StatementReadSnapshot>,
    ) -> CreateTableAsContext<'a, StatementReadSnapshot> {
        CreateTableAsContext {
            creation: self.relation_creation_context(),
            analysis_scope,
            routines: self,
            queries: self,
            namespace: self,
            publication: self,
            vectors: self,
            notices: &self.runtime.notices,
        }
    }
}
impl TableAsTransactions<StatementReadSnapshot> for Engine {
    fn explain_existing_target(
        &self,
        name: &str,
        if_not_exists: bool,
        persistence: RelationPersistence,
    ) -> Result<bool, SQLError> {
        let scope = super::query_scope::new_for_current_routine(self)?;
        uqa_execution::schema::ctas::explain_existing_target(
            &self.create_table_as_context(&scope),
            name,
            if_not_exists,
            persistence,
        )
    }
    fn transaction_is_active(&self) -> bool {
        self.transaction_depth() != 0
    }
    fn with_new_transaction(
        &self,
        write: TableAsWrite<'_, StatementReadSnapshot>,
    ) -> Result<SQLResult, SQLError> {
        self.transaction(|engine| engine.with_current_scope(write))
    }
    fn with_current_scope(
        &self,
        write: TableAsWrite<'_, StatementReadSnapshot>,
    ) -> Result<SQLResult, SQLError> {
        let scope = super::query_scope::new_for_current_routine(self)?;
        write(&self.create_table_as_context(&scope))
    }
}
impl TableCreationTransactions for Engine {
    fn with_new_table_transaction(
        &self,
        write: TableCreationWrite<'_>,
    ) -> Result<SQLResult, SQLError> {
        self.transaction(|engine| {
            let result = write(&engine.create_table_context())?;
            engine.publish_catalog_constraint_tuples()?;
            Ok(result)
        })
    }
}
impl TableAsQuerySource for Engine {
    fn planning_control(&self) -> Result<uqa_core::memory::OwnedProductionControl, SQLError> {
        uqa_sql::plan::ExecutablePlanOptimizer::planning_control(self)
    }

    fn optimize(&self, plan: &QueryPlan) -> Result<uqa_sql::plan::OwnedQueryPlan, SQLError> {
        crate::capabilities::statement_planning::optimize_engine_query(
            self,
            std::borrow::Cow::Borrowed(plan),
        )
    }
    fn execute(
        &self,
        plan: &QueryPlan,
        params: &[SQLParam],
        measurement: Option<&uqa_execution::query::measurement::QueryMeasurement>,
    ) -> Result<SQLResult, SQLError> {
        let mut scope = super::query_scope::new_for_current_routine(self)?;
        uqa_execution::query::statement::execute_query_plan_measured(
            &self.query_execution_context(),
            plan,
            params,
            &mut scope,
            measurement,
        )
    }
}
impl TableAsNamespace for Engine {
    fn relation_exists(&self, name: &str) -> Result<bool, SQLError> {
        self.relation_kind_at(name)
            .map(|kind| kind.is_some())
            .map_err(|error| storage_error("CREATE TABLE AS", &error))
    }

    fn prepare_writer(&self) -> Result<bool, SQLError> {
        self.prepare_explicit_transaction_writer()
    }
}
impl TableAsPublication for Engine {
    fn create_relation(
        &self,
        name: &str,
        persistence: RelationPersistence,
        on_commit: OnCommitAction,
        owner: &uqa_execution::catalog::security::roles::locking::RoleBinding,
    ) -> Result<(), SQLError> {
        self.create_table_with_lifecycle(
            name,
            uqa_analysis::analyzer::standard_analyzer("english"),
            Vec::new(),
            persistence,
            on_commit,
            owner,
            None,
        )
        .map_err(|error| storage_error("CREATE TABLE AS", &error))
    }
    fn create_vector_field(
        &self,
        name: &str,
        column: &str,
        dimensions: u32,
    ) -> Result<bool, SQLError> {
        self.install_vector_field(
            name,
            column.into(),
            dimensions,
            uqa_storage::VectorIndexSpec::BruteForce,
            false,
            true,
        )
        .map_err(|error| storage_error("CREATE TABLE AS vector field", &error))
    }
    fn publish_columns(&self, name: &str, columns: &[ColumnDef]) -> Result<(), SQLError> {
        let constraints = self
            .try_declared_table_constraints(name)
            .map_err(|error| storage_error("CREATE TABLE AS schema", &error))?;
        uqa_execution::schema::publication::replace_constraint_state(
            &self.schema_publication_context(),
            name,
            columns.to_vec(),
            constraints,
        )
        .map_err(|error| storage_error("CREATE TABLE AS schema", &error))
    }
    fn insert_document(
        &self,
        table: &str,
        id: DocId,
        document: Document,
        vectors: DocumentVectors,
    ) -> Result<(), SQLError> {
        self.add_document_with_vector_values_inner(
            table,
            id,
            document,
            vectors,
            uqa_execution::mutation::publication::InsertedIdentity::Unused,
        )
    }
}

impl Engine {
    pub(crate) fn table_declaration_context(
        &self,
    ) -> uqa_sql::schema::table_creation::declaration::CreateTableAnalysisContext<'_> {
        uqa_sql::schema::table_creation::declaration::CreateTableAnalysisContext {
            types: self,
            schema: self,
            bindings: self,
            inheritance: uqa_sql::schema::inheritance::InheritanceContext {
                catalog: self,
                partitions: self.partition_context(),
                roles: self,
            },
            index_names: self,
            foreign_keys: self.foreign_key_definition_context(),
        }
    }
}

impl Engine {
    pub(crate) fn create_table_context(
        &self,
    ) -> uqa_execution::schema::table_creation::CreateTableContext<'_> {
        let runtime = self.query_runtime_view();
        uqa_execution::schema::table_creation::CreateTableContext {
            creation: self.relation_creation_context(),
            namespace: self,
            analysis: self.table_declaration_context(),
            sequences: self.implicit_sequence_context(),
            ownership: self.implicit_ownership_context(),
            schema_transactions: self,
            publication: self,
            identities: self.catalog_identity_reservation_context(),
            notices: runtime.notices,
        }
    }
}
impl uqa_execution::schema::table_creation::TableCreationNamespace for Engine {
    fn prepare_writer(&self) -> Result<bool, SQLError> {
        self.prepare_explicit_transaction_writer()
    }

    fn relation_exists(&self, name: &str) -> Result<bool, SQLError> {
        self.resolve_bound_relation_kind(name)
            .map(|resolution| matches!(resolution, super::RelationResolution::Found(_, _)))
    }
}
impl uqa_execution::schema::table_creation::TableCreationPublication for Engine {
    fn create_table(
        &self,
        name: &str,
        persistence: RelationPersistence,
        on_commit: OnCommitAction,
        owner: &uqa_execution::catalog::security::roles::locking::RoleBinding,
        catalog_oids: uqa_sql::catalog::relation_oids::RelationCatalogOids,
    ) -> uqa_storage::StorageBackendResult<()> {
        self.create_table_with_lifecycle(
            name,
            uqa_analysis::analyzer::standard_analyzer("english"),
            Vec::new(),
            persistence,
            on_commit,
            owner,
            Some(catalog_oids),
        )
    }
    fn create_vector_field(
        &self,
        table: &str,
        field: String,
        dimensions: u32,
    ) -> uqa_storage::StorageBackendResult<bool> {
        self.install_vector_field(
            table,
            field,
            dimensions,
            uqa_storage::VectorIndexSpec::BruteForce,
            false,
            true,
        )
    }
    fn install_hierarchy(
        &self,
        table: &str,
        hierarchy: uqa_sql::ast::TableHierarchy,
    ) -> uqa_storage::StorageBackendResult<()> {
        self.install_table_hierarchy(table, hierarchy)
    }
    fn validate_default_partition_rows(
        &self,
        parent: &str,
        bound: &uqa_sql::ast::PartitionBound,
    ) -> Result<(), SQLError> {
        uqa_execution::schema::hierarchy::validate_default_partition_exclusion(
            &self.hierarchy_execution_context(),
            parent,
            bound,
        )
    }
    fn persist_schema(&self, table: &str) -> uqa_storage::StorageBackendResult<bool> {
        self.try_persist_table_schema(table)
    }
    fn refresh_value_indexes(&self, table: &str) -> uqa_storage::StorageBackendResult<()> {
        self.refresh_value_indexes_for_table(table)
    }
}
