//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical CREATE INDEX build ordering and catalog publication.
use super::progress::IndexBuildProgress;
use uqa_sql::schema::indexes::options::IndexBuilder;
use uqa_sql::{
    ast::CreateIndex,
    catalog::index::IndexDefinition,
    schema::indexes::{
        keys::require_column_key,
        names::{allocate_index_name_from_attributes, IndexNameCatalog},
        vectors::{resolve_vector_index_columns, resolve_vector_index_target, VectorIndexCatalog},
    },
    schema::SchemaExpressionCatalog,
    semantics::conflict::InferenceBindingScope,
    SQLError, SQLResult,
};
use uqa_storage::vector_index::{HNSWIndexParams, IVFIndexParams, VectorIndexSpec};
pub trait IndexCreationNamespace {
    fn ensure_table_owner(&self, table: &str) -> Result<(), SQLError>;
    fn relation_exists(&self, name: &str) -> Result<bool, SQLError>;
}
/// Physical publication joins the caller's active statement or initial-restoration transaction.
pub trait IndexCreationPublication: super::registry::IndexRegistryPublication {
    fn create_concurrent_index(&self, statement: CreateIndex) -> Result<(), SQLError>;
    /// Run stored expressions as the heap owner, independently of progress tracking.
    fn index_owner_scope(
        &self,
        table: &str,
    ) -> Result<Box<dyn crate::routines::configuration::RoutineConfigurationGuard + '_>, SQLError>;
    fn begin_index_build(
        &self,
        _table: &str,
        _builder: IndexBuilder,
        _command: uqa_sql::catalog::backend_progress::create_index::Command,
        _index: Option<i64>,
    ) -> Result<Option<Box<dyn IndexBuildProgress + '_>>, SQLError> {
        Ok(None)
    }
    fn publish_create_index(
        &self,
        relation: &uqa_core::RelationIdentity,
        definition: &IndexDefinition,
        command: IndexBuildCommand<'_>,
    ) -> Result<(), SQLError>;
    fn create_diskann_field(
        &self,
        row: &uqa_storage::CatalogIndexRow,
        field: &str,
        dimensions: u32,
        parameters: uqa_storage::vector_index::DiskANNIndexParams,
    ) -> Result<(), SQLError>;
    fn add_text_field(
        &self,
        table: &str,
        column: &str,
        analyzer: Option<&str>,
    ) -> Result<(), SQLError>;
    fn build_text_field(
        &self,
        table: &str,
        column: &str,
        analyzer: Option<&str>,
        _progress: Option<&dyn IndexBuildProgress>,
    ) -> Result<(), SQLError> {
        self.add_text_field(table, column, analyzer)
    }
    fn rebuild_vector_field(
        &self,
        table: &str,
        column: &str,
        dimensions: u32,
        spec: VectorIndexSpec,
    ) -> Result<bool, SQLError>;
}

#[derive(Clone, Copy)]
pub struct IndexBuildCommand<'a> {
    pub statement: &'a CreateIndex,
    pub builder: IndexBuilder,
    pub keys: &'a super::IndexBuildContext<'a>,
    pub progress: Option<&'a dyn IndexBuildProgress>,
}

impl IndexBuildCommand<'_> {
    pub(super) fn check_partition(&self, table: &str) -> Result<(), SQLError> {
        if self.statement.unique {
            if let Some(spec) = self.keys.catalog.table_hierarchy(table)?.partition_spec {
                uqa_sql::schema::indexes::unique::validate_unique_partition_keys(
                    table,
                    &self.statement.columns,
                    &self.statement.column_order,
                    &spec,
                )?;
            }
        }
        Ok(())
    }
}

pub struct IndexCreationContext<'a> {
    pub creation: crate::schema::namespaces::relations::RelationCreationContext<'a>,
    pub namespace: &'a dyn IndexCreationNamespace,
    pub names: &'a dyn IndexNameCatalog,
    pub schema: &'a dyn SchemaExpressionCatalog,
    pub bindings: &'a dyn InferenceBindingScope,
    pub unique: super::IndexBuildContext<'a>,
    pub vectors: &'a dyn VectorIndexCatalog,
    pub publication: &'a dyn IndexCreationPublication,
    pub notices: &'a crate::query::NoticeQueue,
}
pub fn run_create_index(
    context: &IndexCreationContext<'_>,
    c: CreateIndex,
) -> Result<SQLResult, SQLError> {
    if c.mode.concurrent() {
        context.publication.create_concurrent_index(c)?;
    } else {
        create(context, c)?;
    }
    Ok(SQLResult::empty())
}

/// An ordinary command installs its keys here. A concurrent command commits the same declaration first and returns the new relation for the build transaction.
pub fn create(
    context: &IndexCreationContext<'_>,
    mut c: CreateIndex,
) -> Result<Option<uqa_core::RelationIdentity>, SQLError> {
    c.table = context
        .creation
        .resolve_index_table(&c.table)?
        .ok_or_else(|| SQLError::UnknownTable(c.table.clone()))?;
    context.namespace.ensure_table_owner(&c.table)?;
    context.creation.ensure_existing_create(&c.table)?;

    let table_relation = uqa_core::RelationIdentity::from_legacy_name(&c.table)
        .map_err(|error| SQLError::Internal(format!("resolve index table: {error}")))?;
    let hierarchy = context.unique.catalog.table_hierarchy(&c.table)?;
    if c.mode.concurrent() {
        // Reject partitioned parents before selecting the local build strategy.
        if hierarchy.partition_spec.is_some() {
            return Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: format!(
                    r#"cannot create index on partitioned table "{}" concurrently"#,
                    table_relation.name
                ),
            });
        }
        let persistence = context
            .publication
            .index_table_persistence(&c.table)
            .map_err(|error| crate::storage_errors::storage_error("CREATE INDEX", &error))?;
        c.mode = c.mode.for_table(persistence);
    }
    let name = if let Some(name) = c.name.as_ref() {
        name.clone()
    } else {
        allocate_index_name_from_attributes(
            context.names,
            &table_relation,
            &uqa_sql::schema::indexes::keys::attribute_names(&c),
        )?
    };
    let relation = uqa_core::RelationIdentity::new(&table_relation.schema, &name);
    uqa_sql::schema::indexes::system_columns::reject_system_column_index(
        &context
            .schema
            .schema_expression_columns(&c.table)?
            .unwrap_or_default(),
        &c,
        hierarchy.partition_spec.as_ref(),
        |expression| {
            let binding = context.bindings.binding_scope()?;
            uqa_sql::schema::indexes::prepare_index_expression(
                context.schema,
                &binding.context(),
                &c.table,
                &mut expression.clone(),
            )
        },
    )?;
    let mut definition = uqa_sql::schema::indexes::keys::prepare_index_definition(
        context.schema,
        context.bindings,
        &mut c,
    )?;
    let builder = IndexBuilder::resolve(&c)?;
    let method = builder.method().name;
    super::validate_index_declaration(context.unique.catalog, &c)?;
    match builder {
        IndexBuilder::DiskANN => super::diskann::prepare(context.vectors, &mut c)?,
        IndexBuilder::IVF | IndexBuilder::HNSW => {
            vector_index_spec(builder, &c.options)?;
            resolve_vector_index_columns(context.vectors, &c, method)?;
        }
        IndexBuilder::GIN => {
            for key in &c.columns {
                require_column_key(key, method)?;
            }
        }
        IndexBuilder::BTree | IndexBuilder::Hash => {}
    }

    let progress = if c.mode.concurrent() {
        definition.state = uqa_sql::catalog::index::IndexState::Building;
        None
    } else {
        context.publication.begin_index_build(
            &c.table,
            builder,
            uqa_sql::catalog::backend_progress::create_index::Command::Create,
            None,
        )?
    };
    let published = publish_prepared(
        context,
        &c,
        &relation,
        &definition,
        builder,
        progress.as_deref(),
    )?;
    Ok((published && c.mode.concurrent()).then_some(relation))
}

/// Recreate an index selected by an authorized type alteration, after its old address is removed. The caller retains the table lock and its exact identity; an index has its table's owner.
pub(crate) fn rebuild_index(
    context: &IndexCreationContext<'_>,
    mut statement: CreateIndex,
    relation: &uqa_core::RelationIdentity,
) -> Result<(), SQLError> {
    let definition = uqa_sql::schema::indexes::keys::prepare_index_definition(
        context.schema,
        context.bindings,
        &mut statement,
    )?;
    let builder = IndexBuilder::resolve(&statement)?;
    super::validate_index_declaration(context.unique.catalog, &statement)?;
    publish_prepared(context, &statement, relation, &definition, builder, None).map(|_| ())
}

fn publish_prepared(
    context: &IndexCreationContext<'_>,
    c: &CreateIndex,
    relation: &uqa_core::RelationIdentity,
    definition: &IndexDefinition,
    builder: IndexBuilder,
    progress: Option<&dyn IndexBuildProgress>,
) -> Result<bool, SQLError> {
    let name = &relation.name;
    if context
        .namespace
        .relation_exists(&relation.qualified_name())?
    {
        if c.if_not_exists {
            context.notices.push(
                uqa_sql::SQLNotice::notice(format!("relation \"{name}\" already exists, skipping"))
                    .with_sqlstate("42P07"),
            );
            return Ok(false);
        }
        return Err(SQLError::Routine {
            sqlstate: "42P07".into(),
            message: format!("relation \"{name}\" already exists"),
        });
    }

    // Publish the original option values and bound key metadata so reopening restores the same physical index.
    let method = builder.method();
    if method.indexes_vector_fields() {
        resolve_vector_index_target(context.vectors, c, method.name)?;
    }

    context.creation.reserve_name(&relation.qualified_name())?;
    let _owner = context.publication.index_owner_scope(&c.table)?;
    if definition.state.ready() && builder != IndexBuilder::DiskANN {
        build_physical_index(context.vectors, context.publication, c, builder, progress)?;
    }
    context.publication.publish_create_index(
        relation,
        definition,
        IndexBuildCommand {
            statement: c,
            builder,
            keys: &context.unique,
            progress,
        },
    )?;
    Ok(true)
}

pub(super) fn build_physical_index(
    vectors: &dyn VectorIndexCatalog,
    publication: &dyn IndexCreationPublication,
    c: &CreateIndex,
    builder: IndexBuilder,
    progress: Option<&dyn IndexBuildProgress>,
) -> Result<(), SQLError> {
    match builder {
        IndexBuilder::GIN => {
            for col in &c.columns {
                let analyzer = c
                    .options
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("analyzer"))
                    .map(|(_, v)| v.as_str());
                let column = require_column_key(col, builder.method().name)?;
                publication.build_text_field(&c.table, column, analyzer, progress)?;
            }
        }
        IndexBuilder::BTree | IndexBuilder::Hash => {}
        IndexBuilder::IVF | IndexBuilder::HNSW => {
            create_vector_index(vectors, publication, c, builder)?;
        }
        IndexBuilder::DiskANN => {
            return Err(SQLError::Internal(
                "DiskANN build requires its catalog identity".into(),
            ))
        }
    }
    Ok(())
}

fn create_vector_index(
    catalog: &dyn VectorIndexCatalog,
    publication: &dyn IndexCreationPublication,
    statement: &CreateIndex,
    builder: IndexBuilder,
) -> Result<(), SQLError> {
    let access_method = builder.method().name;
    let spec = vector_index_spec(builder, &statement.options)?;
    let target = resolve_vector_index_columns(catalog, statement, access_method)?;
    for (column, dimensions) in target.fields {
        if !publication.rebuild_vector_field(&target.table, column, dimensions, spec)? {
            return Err(SQLError::Unsupported(format!(
                "CREATE INDEX USING {access_method}: relation `{}` does not exist",
                target.table
            )));
        }
    }
    Ok(())
}
fn vector_index_spec(
    builder: IndexBuilder,
    options: &[(String, String)],
) -> Result<VectorIndexSpec, SQLError> {
    use uqa_sql::schema::indexes::options::{parse_hnsw_index_options, parse_ivf_index_options};
    match builder {
        IndexBuilder::IVF => {
            let parsed = parse_ivf_index_options(options)?;
            let defaults = IVFIndexParams::default();
            Ok(VectorIndexSpec::IVF(IVFIndexParams {
                nlist: parsed.nlist.unwrap_or(defaults.nlist),
                nprobe: parsed.nprobe.unwrap_or(defaults.nprobe),
                train_threshold: parsed.train_threshold.unwrap_or(defaults.train_threshold),
            }))
        }
        IndexBuilder::HNSW => {
            let parsed = parse_hnsw_index_options(options)?;
            let defaults = HNSWIndexParams::default();
            let params = HNSWIndexParams {
                m: parsed.m.unwrap_or(defaults.m),
                ef_construction: parsed.ef_construction.unwrap_or(defaults.ef_construction),
                ef_search: parsed.ef_search.unwrap_or(defaults.ef_search),
                rebuild_threshold: parsed
                    .rebuild_threshold
                    .unwrap_or(defaults.rebuild_threshold),
                seed: parsed.seed.unwrap_or(defaults.seed),
            };
            params
                .validate()
                .map(VectorIndexSpec::HNSW)
                .map_err(|error| {
                    SQLError::TypeMismatch(format!("CREATE INDEX USING hnsw: {error}"))
                })
        }
        _ => unreachable!("vector access method was validated above"),
    }
}
