//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! CREATE TABLE AS source execution, lock ordering, and physical row publication.
use crate::mutation::{constraints::context::ConstraintCatalog, publication::DocumentVectors};
use crate::query::CTEScope;
use uqa_core::DocId;
use uqa_sql::schema::table_creation::create_table_as_columns;
use uqa_sql::{
    ast::{ColumnDef, ColumnType, OnCommitAction, RelationPersistence},
    plan::QueryPlan,
    routines::RoutineResolution,
    SQLError, SQLParam, SQLResult,
};
use uqa_storage::document_store::Document;

pub mod entry;
mod source;

/// Optimize and execute at the call boundary so writer promotion cannot leave a stale query generation.
pub trait TableAsQuerySource {
    fn planning_control(&self) -> Result<uqa_core::memory::OwnedProductionControl, SQLError>;
    fn optimize(&self, plan: &QueryPlan) -> Result<uqa_sql::plan::OwnedQueryPlan, SQLError>;
    fn execute(
        &self,
        plan: &QueryPlan,
        params: &[SQLParam],
        measurement: Option<&crate::query::measurement::QueryMeasurement>,
    ) -> Result<SQLResult, SQLError>;
}
pub trait TableAsNamespace {
    fn relation_exists(&self, name: &str) -> Result<bool, SQLError>;
    fn prepare_writer(&self) -> Result<bool, SQLError>;
}
pub trait TableAsPublication {
    fn create_relation(
        &self,
        name: &str,
        persistence: RelationPersistence,
        on_commit: OnCommitAction,
        owner: &crate::catalog::security::roles::locking::RoleBinding,
    ) -> Result<(), SQLError>;
    fn create_vector_field(
        &self,
        name: &str,
        column: &str,
        dimensions: u32,
    ) -> Result<bool, SQLError>;
    fn publish_columns(&self, name: &str, columns: &[ColumnDef]) -> Result<(), SQLError>;
    fn insert_document(
        &self,
        table: &str,
        id: DocId,
        document: Document,
        vectors: DocumentVectors,
    ) -> Result<(), SQLError>;
}
pub struct CreateTableAsContext<'a, S: Clone> {
    pub creation: crate::schema::namespaces::relations::RelationCreationContext<'a>,
    pub analysis_scope: &'a CTEScope<S>,
    pub routines: &'a dyn RoutineResolution,
    pub queries: &'a dyn TableAsQuerySource,
    pub namespace: &'a dyn TableAsNamespace,
    pub publication: &'a dyn TableAsPublication,
    pub vectors: &'a dyn ConstraintCatalog,
    pub notices: &'a crate::query::NoticeQueue,
}
pub struct CreateTableAsExecution<'a> {
    pub name: &'a str,
    pub placement: &'a uqa_sql::ast::RelationPlacement,
    pub if_not_exists: bool,
    pub column_names: &'a [String],
    pub with_no_data: bool,
    pub persistence: uqa_sql::ast::RelationPersistence,
    pub on_commit: uqa_sql::ast::OnCommitAction,
    pub query: &'a uqa_sql::plan::QueryPlan,
    /// EXPLAIN's selected execution; the original query still supplies the declared schema.
    pub explained: Option<crate::query::measurement::ExplainedQuery<'a>>,
    pub params: &'a [SQLParam],
}

pub fn run_create_table_as<S: Clone>(
    context: &CreateTableAsContext<'_, S>,
    execution: &CreateTableAsExecution<'_>,
) -> Result<SQLResult, SQLError> {
    let owner = context.creation.bind_owner()?;
    // PostgreSQL analyzes the CTAS source before target namespace resolution, collisions, or schema CREATE. Source execution still follows target validation, so an existing target wins over runtime expression errors and row locks.
    let temporary = context
        .creation
        .targets_temporary_namespace(execution.name, execution.persistence)?;
    let temporary_privilege_error = if temporary {
        context.creation.ensure_temporary_privilege().err()
    } else {
        None
    };
    let query_schema = crate::query::binding::analyze_query_plan_schema(
        context.routines,
        execution.query,
        execution.params,
        context.analysis_scope,
        None,
    )?;
    if let Some(error) = temporary_privilege_error {
        return Err(error);
    }
    let preliminary_name =
        create_table_as_target_name(&context.creation, execution.name, temporary)?;
    if should_skip_existing_create_table_as(context, &preliminary_name, execution)? {
        return Ok(SQLResult::empty().with_command_tag("CREATE TABLE AS"));
    }
    let columns = create_table_as_columns(&query_schema, execution.column_names)?;
    if !temporary {
        context.creation.ensure_create(&preliminary_name)?;
    }
    // `DefineRelation` adjusts the persistence after the namespace's CREATE check and before it describes the columns.
    let persistence = context
        .creation
        .adjusted_persistence(&preliminary_name, execution.persistence)?;
    // create_ctas_internal describes the relation before a source tuple is read.
    context.creation.prepare_query_relation(
        context.routines,
        &columns,
        execution.placement,
        persistence,
        &owner,
    )?;
    context.creation.retain_owner(&owner)?;
    let source = source::SelectedSource::new(context.queries, execution)?;
    // A locking source must acquire and recheck every tuple before this session promotes its deferred backend transaction. Promoting first would invert the global writer and tuple-lock order against a concurrent updater. The target is checked again after promotion so a concurrent relation create still wins atomically.
    let locking_result = if !execution.with_no_data && source.has_row_locks()? {
        Some(source.execute()?)
    } else {
        None
    };
    if !temporary {
        context.namespace.prepare_writer()?;
    }
    let name = create_table_as_target_name(&context.creation, execution.name, temporary)?;
    if should_skip_existing_create_table_as(context, &name, execution)? {
        return Ok(SQLResult::empty().with_command_tag("CREATE TABLE AS"));
    }
    let name = if temporary {
        name
    } else {
        context.creation.persistent_relation_name(execution.name)?
    };
    let result = if execution.with_no_data {
        None
    } else if let Some(result) = locking_result {
        Some(result)
    } else {
        Some(source.execute()?)
    };
    if let Some(result) = &result {
        if result.columns.len() != columns.len() {
            return Err(SQLError::Internal(format!(
                "CREATE TABLE AS query schema width {} changed to {} during execution",
                columns.len(),
                result.columns.len()
            )));
        }
    }
    create_table_as_relation(
        context.publication,
        &name,
        &columns,
        persistence,
        execution.on_commit,
        &owner,
    )?;
    let affected = result.as_ref().map_or(Ok(0), |result| {
        materialize_create_table_as_rows(
            context.publication,
            context.vectors,
            &name,
            &columns,
            result,
        )
    })?;
    let tag = if execution.with_no_data {
        "CREATE TABLE AS".to_string()
    } else {
        format!("SELECT {affected}")
    };
    Ok(SQLResult::from_affected(affected).with_command_tag(tag))
}

fn create_table_as_target_name(
    namespace: &crate::schema::namespaces::relations::RelationCreationContext<'_>,
    name: &str,
    temporary: bool,
) -> Result<String, SQLError> {
    if temporary {
        namespace.temporary_name(name)
    } else {
        namespace.resolve_persistent_name(name)
    }
}

/// `CreateTableAsRelExists`: whether an existing relation of the target's name skips the statement under `IF NOT EXISTS`, which reports it with a notice; otherwise the name is taken. Both name the relation as written.
fn should_skip_existing_create_table_as<S: Clone>(
    context: &CreateTableAsContext<'_, S>,
    name: &str,
    execution: &CreateTableAsExecution<'_>,
) -> Result<bool, SQLError> {
    existing_target(context, name, execution.name, execution.if_not_exists)
}

/// EXPLAIN observes destination collisions before optimizing or running the source, including when ANALYZE is absent.
pub fn explain_existing_target<S: Clone>(
    context: &CreateTableAsContext<'_, S>,
    name: &str,
    if_not_exists: bool,
    persistence: RelationPersistence,
) -> Result<bool, SQLError> {
    let temporary = context
        .creation
        .targets_temporary_namespace(name, persistence)?;
    let resolved = create_table_as_target_name(&context.creation, name, temporary)?;
    existing_target(context, &resolved, name, if_not_exists)
}

fn existing_target<S: Clone>(
    context: &CreateTableAsContext<'_, S>,
    name: &str,
    requested_name: &str,
    if_not_exists: bool,
) -> Result<bool, SQLError> {
    if !context.namespace.relation_exists(name)? {
        return Ok(false);
    }
    if if_not_exists {
        context.creation.skip_existing_relation(name)?;
    }
    context
        .notices
        .push(uqa_sql::schema::table_creation::existing_create_as_target(
            requested_name,
            if_not_exists,
        )?);
    Ok(true)
}

fn create_table_as_relation(
    publication: &dyn TableAsPublication,
    name: &str,
    columns: &[uqa_sql::ast::ColumnDef],
    persistence: uqa_sql::ast::RelationPersistence,
    on_commit: uqa_sql::ast::OnCommitAction,
    owner: &crate::catalog::security::roles::locking::RoleBinding,
) -> Result<(), SQLError> {
    publication.create_relation(name, persistence, on_commit, owner)?;
    for column in columns {
        if let ColumnType::Vector(dimensions) | ColumnType::Tensor(dimensions) = column.ty {
            publication.create_vector_field(name, &column.name, dimensions)?;
        }
    }
    publication.publish_columns(name, columns)?;
    Ok(())
}

fn materialize_create_table_as_rows(
    publication: &dyn TableAsPublication,
    vectors: &dyn ConstraintCatalog,
    name: &str,
    columns: &[uqa_sql::ast::ColumnDef],
    result: &SQLResult,
) -> Result<u64, SQLError> {
    for (row_index, _) in result.rows.iter().enumerate() {
        let doc_id = u64::try_from(row_index)
            .ok()
            .and_then(|index| index.checked_add(1))
            .ok_or_else(|| SQLError::Internal("CREATE TABLE AS row count overflow".into()))?;
        let mut document = Document::new();
        for (column_index, column) in columns.iter().enumerate() {
            let value = result
                .value_at(row_index, column_index)
                .cloned()
                .ok_or_else(|| {
                    SQLError::Internal(format!(
                        "CREATE TABLE AS row {row_index} is missing column {column_index}"
                    ))
                })?;
            document.insert(column.name.clone(), value);
        }
        let vectors = crate::mutation::vectors::document_vectors(vectors, name, &document)?;
        publication.insert_document(name, doc_id, document, vectors)?;
    }
    u64::try_from(result.rows.len())
        .map_err(|_| SQLError::Internal("CREATE TABLE AS row count overflow".into()))
}
