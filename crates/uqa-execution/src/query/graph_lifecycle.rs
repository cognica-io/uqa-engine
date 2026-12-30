//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native and AGE graph command scheduling and result values.

use crate::storage_errors::storage_error;
use crate::{eval_scalar, ScalarEvalContext};
use uqa_core::{ScoredEntry, Value};
use uqa_graph::{GraphLabelInfo, LabelKind};
use uqa_sql::{
    expr::EngineHook,
    semantics::graph_commands::{
        age_bool, age_error, age_graph_name, age_name, graph_create_name, graph_drop_name,
        validate_graph_drop_cascade, AGE_DEPENDENT_OBJECTS_STILL_EXIST, AGE_DUPLICATE_SCHEMA,
        AGE_FEATURE_NOT_SUPPORTED, AGE_INVALID_PARAMETER_VALUE, AGE_UNDEFINED_SCHEMA,
        AGE_UNDEFINED_TABLE,
    },
    SQLError, SQLNotice, SQLParam, ScalarExpr,
};
use uqa_storage::{StorageBackendError, StorageBackendResult};

/// Graph catalog operations inside the public graph API's existing transaction boundary.
pub trait GraphLifecycle {
    fn graph_notice(&self, notice: SQLNotice);
    fn has_graph(&self, name: &str) -> StorageBackendResult<bool>;
    fn has_namespace(&self, name: &str) -> StorageBackendResult<bool>;
    fn create_graph(&self, name: String) -> StorageBackendResult<bool>;
    fn drop_graph(&self, name: &str) -> StorageBackendResult<bool>;
    fn list_graph_labels(&self, graph: &str) -> StorageBackendResult<Option<Vec<GraphLabelInfo>>>;
    fn create_graph_label(
        &self,
        graph: &str,
        label: &str,
        kind: LabelKind,
    ) -> StorageBackendResult<bool>;
    fn drop_graph_label(&self, graph: &str, label: &str) -> StorageBackendResult<bool>;
    fn graph_label_relation_dependents(
        &self,
        graph: &str,
        label: &str,
    ) -> StorageBackendResult<Vec<String>>;
    fn rename_graph(&self, from: &str, to: &str) -> StorageBackendResult<bool>;
}

pub fn run_graph_create(
    runtime: &dyn GraphLifecycle,
    args: &[ScalarExpr],
    params: &[SQLParam],
    hook: &dyn EngineHook,
) -> Result<Vec<ScoredEntry>, SQLError> {
    let ctx = ScalarEvalContext::new(None, params).with_function_hook(hook);
    run_graph_create_with_evaluator(runtime, args, &mut |expr| eval_scalar(expr, &ctx))?;
    Ok(Vec::new())
}

pub fn run_graph_create_with_evaluator(
    runtime: &dyn GraphLifecycle,
    args: &[ScalarExpr],
    evaluate: &mut dyn FnMut(&ScalarExpr) -> Result<Value, SQLError>,
) -> Result<bool, SQLError> {
    let name = graph_create_name(args, evaluate)?;
    runtime
        .create_graph(name)
        .map_err(|err| storage_error("create graph", &err))
}

pub fn run_graph_drop(
    runtime: &dyn GraphLifecycle,
    args: &[ScalarExpr],
    params: &[SQLParam],
    hook: &dyn EngineHook,
) -> Result<Vec<ScoredEntry>, SQLError> {
    let ctx = ScalarEvalContext::new(None, params).with_function_hook(hook);
    run_graph_drop_with_evaluator(runtime, args, &mut |expr| eval_scalar(expr, &ctx))?;
    Ok(Vec::new())
}

pub fn run_graph_drop_with_evaluator(
    runtime: &dyn GraphLifecycle,
    args: &[ScalarExpr],
    evaluate: &mut dyn FnMut(&ScalarExpr) -> Result<Value, SQLError>,
) -> Result<bool, SQLError> {
    let name = graph_drop_name(args, evaluate)?;
    let graph_exists = runtime
        .has_graph(&name)
        .map_err(|err| storage_error("read graph catalog", &err))?;
    validate_graph_drop_cascade(&name, graph_exists, args.get(1), evaluate)?;
    runtime
        .drop_graph(&name)
        .map_err(|err| storage_error("drop graph", &err))
}

fn age_graph_catalog_error(error: StorageBackendError) -> SQLError {
    storage_error("read graph catalog", &error)
}

/// Execute the selected AGE command with arguments in declaration order.
pub(super) fn run_age_lifecycle<'a>(
    runtime: &dyn GraphLifecycle,
    command: uqa_sql::catalog::builtin_routines::AGELifecycleCommand,
    invocation: Option<&uqa_sql::ast::RoutineInvocationBinding>,
    arguments: impl Iterator<Item = &'a Value>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
    use uqa_sql::catalog::builtin_routines::{AGEFunction, AGELifecycleCommand as Command};

    let signature = AGEFunction::Lifecycle(command).entry();
    let _held = control.reserve(signature.argument_types.len() * std::mem::size_of::<&Value>())?;
    let args = crate::catalog::arguments::ordered(
        signature,
        command.default_arguments(),
        invocation,
        arguments,
    )?;
    let args = args.as_slice();
    let value = match command {
        Command::GraphExists => run_age_graph_exists(runtime, args),
        Command::CreateGraph => run_age_create_graph(runtime, args),
        Command::DropGraph => run_age_drop_graph(runtime, args),
        Command::CreateVertexLabel => run_age_create_label(runtime, LabelKind::Vertex, args),
        Command::CreateEdgeLabel => run_age_create_label(runtime, LabelKind::Edge, args),
        Command::DropLabel => run_age_drop_label(runtime, args),
        Command::AlterGraph => run_age_alter_graph(runtime, args),
    }?;
    Ok(control.copy_value(&value)?)
}

/// `SELECT create_graph('name')` with AGE semantics: validates the name,
/// rejects duplicate graphs and namespace collisions, and returns void
/// on success. The graph namespace is reserved like AGE's `CREATE SCHEMA`.
fn run_age_create_graph(runtime: &dyn GraphLifecycle, args: &[&Value]) -> Result<Value, SQLError> {
    let name = age_graph_name(args[0])?;
    if !uqa_graph::age_names::is_valid_graph_name(name) {
        return Err(age_error(
            AGE_INVALID_PARAMETER_VALUE,
            "graph name is invalid",
        ));
    }
    if runtime.has_graph(name).map_err(age_graph_catalog_error)? {
        return Err(age_error(
            AGE_UNDEFINED_SCHEMA,
            format!("graph \"{name}\" already exists"),
        ));
    }
    if runtime
        .has_namespace(name)
        .map_err(age_graph_catalog_error)?
    {
        return Err(age_error(
            AGE_DUPLICATE_SCHEMA,
            format!("schema \"{name}\" already exists"),
        ));
    }
    let message = format!("graph \"{name}\" has been created");
    runtime
        .create_graph(name.to_owned())
        .map_err(|err| storage_error("create graph", &err))?;
    runtime.graph_notice(SQLNotice::notice(message));
    Ok(Value::Void)
}

/// `SELECT drop_graph('name'[, cascade])` with AGE semantics: false uses
/// `DROP SCHEMA ... RESTRICT` and succeeds only after every label relation is
/// gone, while true removes surviving labels; success returns void.
fn run_age_drop_graph(runtime: &dyn GraphLifecycle, args: &[&Value]) -> Result<Value, SQLError> {
    let name = age_graph_name(args[0])?;
    if !runtime.has_graph(name).map_err(age_graph_catalog_error)? {
        return Err(age_error(
            AGE_UNDEFINED_SCHEMA,
            format!("graph \"{name}\" does not exist"),
        ));
    }
    let cascade = age_bool(args[1], "drop_graph.cascade")?;
    let schema = format!("schema {}", uqa_sql::expr::quote_ident(name));
    let mut report = uqa_sql::catalog::dependencies::DependencyReport::new(cascade);
    let labels = runtime
        .list_graph_labels(name)
        .map_err(age_graph_catalog_error)?
        .unwrap_or_default();
    for label in labels {
        let relation = uqa_core::RelationIdentity::new(name, &label.name);
        report.record(
            format!("table {}", relation.qualified_name()),
            Some(&schema),
        );
    }
    let cascade_notice = report.finish(|| Ok(Some(schema)))?;
    runtime
        .drop_graph(name)
        .map_err(|err| storage_error("drop graph", &err))?;
    if let Some(notice) = cascade_notice {
        runtime.graph_notice(notice.into());
    }
    runtime.graph_notice(SQLNotice::notice(format!(
        "graph \"{name}\" has been dropped"
    )));
    Ok(Value::Void)
}

/// `SELECT graph_exists('name')`: AGE returns an agtype boolean, which
/// surfaces through SQL as the agtype text `true` / `false`.
fn run_age_graph_exists(runtime: &dyn GraphLifecycle, args: &[&Value]) -> Result<Value, SQLError> {
    let name = age_graph_name(args[0])?;
    let exists = runtime.has_graph(name).map_err(age_graph_catalog_error)?;
    Ok(Value::Str(uqa_core::agtype::render(&Value::Bool(exists))))
}

/// Shared body of `create_vlabel` / `create_elabel`.
fn run_age_create_label(
    runtime: &dyn GraphLifecycle,
    kind: uqa_graph::LabelKind,
    args: &[&Value],
) -> Result<Value, SQLError> {
    let graph = age_name(args[0], "graph name must not be NULL")?;
    let label = age_name(args[1], "label name must not be NULL")?;
    if !uqa_graph::age_names::is_valid_graph_name(graph) {
        return Err(age_error(
            AGE_INVALID_PARAMETER_VALUE,
            "graph name is invalid",
        ));
    }
    if !uqa_graph::age_names::is_valid_label_name(label) {
        return Err(age_error(
            AGE_INVALID_PARAMETER_VALUE,
            "label name is invalid",
        ));
    }
    if !runtime.has_graph(graph).map_err(age_graph_catalog_error)? {
        return Err(age_error(
            AGE_UNDEFINED_SCHEMA,
            format!("graph \"{graph}\" does not exist."),
        ));
    }
    let labels = runtime
        .list_graph_labels(graph)
        .map_err(age_graph_catalog_error)?
        .unwrap_or_default();
    if !labels
        .iter()
        .any(|entry| entry.name == kind.default_label_name())
    {
        return Err(age_error(
            AGE_UNDEFINED_TABLE,
            format!(
                "relation \"{graph}.{}\" does not exist",
                kind.default_label_name()
            ),
        ));
    }
    let created = runtime
        .create_graph_label(graph, label, kind)
        .map_err(|err| storage_error("create label", &err))?;
    if !created {
        return Err(age_error(
            AGE_UNDEFINED_SCHEMA,
            format!("label \"{label}\" already exists"),
        ));
    }
    let class = match kind {
        LabelKind::Vertex => "VLabel",
        LabelKind::Edge => "ELabel",
    };
    runtime.graph_notice(SQLNotice::notice(format!(
        "{class} \"{label}\" has been created"
    )));
    Ok(Value::Void)
}

/// `SELECT drop_label('graph', 'label'[, force])` with AGE semantics: the
/// label relation is dropped together with every entity that carries the
/// label, `force => true` is rejected exactly like AGE, and a default label
/// is restricted only while user labels of the same kind inherit from it.
fn run_age_drop_label(runtime: &dyn GraphLifecycle, args: &[&Value]) -> Result<Value, SQLError> {
    let graph = age_name(args[0], "graph name must not be NULL")?;
    let label = age_name(args[1], "label name must not be NULL")?;
    let force = age_bool(args[2], "drop_label.force")?;
    if !runtime.has_graph(graph).map_err(age_graph_catalog_error)? {
        return Err(age_error(
            AGE_UNDEFINED_SCHEMA,
            format!("graph \"{graph}\" does not exist"),
        ));
    }
    let labels = runtime
        .list_graph_labels(graph)
        .map_err(age_graph_catalog_error)?
        .unwrap_or_default();
    let Some(entry) = labels.iter().find(|entry| entry.name == label) else {
        return Err(age_error(
            AGE_UNDEFINED_TABLE,
            format!("label \"{label}\" does not exist"),
        ));
    };
    if force {
        return Err(age_error(
            AGE_FEATURE_NOT_SUPPORTED,
            "force option is not supported yet",
        ));
    }
    let dependent_views = runtime
        .graph_label_relation_dependents(graph, label)
        .map_err(|error| storage_error("inspect label dependencies", &error))?;
    if !dependent_views.is_empty() {
        return Err(age_error(
            AGE_DEPENDENT_OBJECTS_STILL_EXIST,
            format!("cannot drop table {graph}.{label} because other objects depend on it"),
        ));
    }
    // AGE issues `DROP TABLE ... RESTRICT`: user label relations inherit from
    // the default relation of their kind, while the graph catalog itself does
    // not depend on either default relation.
    if (entry.id == uqa_graph::VERTEX_DEFAULT_LABEL_ID
        || entry.id == uqa_graph::EDGE_DEFAULT_LABEL_ID)
        && labels.iter().any(|candidate| {
            candidate.id >= uqa_graph::FIRST_USER_LABEL_ID && candidate.kind == entry.kind
        })
    {
        return Err(age_error(
            AGE_DEPENDENT_OBJECTS_STILL_EXIST,
            format!("cannot drop table {graph}.{label} because other objects depend on it"),
        ));
    }
    runtime
        .drop_graph_label(graph, label)
        .map_err(|err| storage_error("drop label", &err))?;
    runtime.graph_notice(SQLNotice::notice(format!(
        "label \"{graph}\".\"{label}\" has been dropped"
    )));
    Ok(Value::Void)
}

/// `SELECT alter_graph('graph', 'RENAME', 'new_name')` with AGE
/// semantics; `RENAME` is the only operation AGE implements.
fn run_age_alter_graph(runtime: &dyn GraphLifecycle, args: &[&Value]) -> Result<Value, SQLError> {
    let graph = age_name(args[0], "graph_name must not be NULL")?;
    let operation = age_name(args[1], "operation must not be NULL")?;
    let new_value = age_name(args[2], "new_value must not be NULL")?;
    if !operation.eq_ignore_ascii_case("RENAME") {
        return Err(age_error(
            AGE_INVALID_PARAMETER_VALUE,
            format!("invalid operation \"{operation}\""),
        ));
    }
    if !uqa_graph::age_names::is_valid_graph_name(new_value) {
        return Err(age_error(
            AGE_INVALID_PARAMETER_VALUE,
            "new graph name is invalid",
        ));
    }
    if !runtime.has_graph(graph).map_err(age_graph_catalog_error)? {
        return Err(age_error(
            AGE_UNDEFINED_SCHEMA,
            format!("graph \"{graph}\" does not exist"),
        ));
    }
    // `RenameSchema` rejects any taken name, including the graph's own
    // current name, so renaming a graph onto itself is a duplicate schema.
    if runtime
        .has_namespace(new_value)
        .map_err(age_graph_catalog_error)?
    {
        return Err(age_error(
            AGE_DUPLICATE_SCHEMA,
            format!("schema \"{new_value}\" already exists"),
        ));
    }
    runtime
        .rename_graph(graph, new_value)
        .map_err(|err| storage_error("rename graph", &err))?;
    runtime.graph_notice(SQLNotice::notice(format!(
        "graph \"{graph}\" renamed to \"{new_value}\""
    )));
    Ok(Value::Void)
}
