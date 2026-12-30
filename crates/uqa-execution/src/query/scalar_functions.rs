//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar catalog, session, graph and model dispatch through typed execution services.

use super::{
    graph_lifecycle::GraphLifecycle,
    model_training::{run_deep_learn_projection, ModelTrainingContext},
};
use crate::catalog::{
    context::CatalogContext,
    projection,
    security::{
        routine_inquiry::has_function_privilege_value,
        sequence_inquiry::SequencePrivilegeReadContext, table_inquiry::TablePrivilegeContext,
        type_inquiry::has_type_privilege_value,
    },
    sequence_introspection::SequenceIntrospectionContext,
};
use uqa_core::Value;
use uqa_sql::catalog::builtin_routines::{BackendFunction, CatalogScalar};
use uqa_sql::catalog::security::privilege_inquiries::ObjectPrivilegeFunction;
use uqa_sql::{
    catalog::{
        roles::{guards::RoleCatalogGuards, RoleReferenceNames},
        security::{
            database_inquiry::DatabasePrivilegeInquiry, schema_inquiry::SchemaPrivilegeInquiry,
        },
    },
    semantics::runtime_scalars::{merge_action_value, no_scalar_arguments, notification_arguments},
    SQLError, ScalarExpr,
};
pub trait ScalarSession: super::generated::GeneratedColumnCatalog {
    fn extension_publication(&self) -> &dyn crate::catalog::extensions::ExtensionPublication;
    fn replication_origin_command(
        &self,
        command: crate::catalog::replication_origins::progress::Command<'_>,
    ) -> Result<Value, SQLError>;

    fn change_replication_origin(
        &self,
        change: crate::catalog::replication_origins::OriginChange,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Value, SQLError>;
    fn backend_process_id(&self) -> i32;
    fn blocking_pids(&self, process_id: i32) -> Result<Vec<i32>, SQLError>;
    fn notify(&self, channel: &str, payload: &str) -> Result<(), SQLError>;
    fn notification_queue_usage(&self) -> Result<f64, SQLError>;
}
pub struct ScalarFunctionContext<'a> {
    pub catalog: CatalogContext<'a>,
    pub sequences: SequenceIntrospectionContext<'a>,
    pub names: &'a dyn RoleReferenceNames,
    pub roles: &'a dyn RoleCatalogGuards,
    pub database: DatabasePrivilegeInquiry<'a>,
    pub schemas: SchemaPrivilegeInquiry<'a>,
    pub sequence_privileges: SequencePrivilegeReadContext<'a>,
    pub tables: TablePrivilegeContext<'a>,
    pub session: &'a dyn ScalarSession,
    pub graphs: &'a dyn GraphLifecycle,
    pub large_objects: super::large_objects::LargeObjectContext<'a>,
    pub models: ModelTrainingContext<'a>,
    pub analyzers: &'a dyn super::scalar_projection::AnalyzerRevisions,
    pub runtime: super::runtime::QueryRuntimeView<'a>,
}
use crate::query::graph_lifecycle::{
    run_age_lifecycle, run_graph_create_with_evaluator, run_graph_drop_with_evaluator,
};
use crate::query::scalar_projection::{run_uqa_highlight_with_runtime, score_projection_value};
use uqa_sql::expr::RowLookup;
use uqa_sql::semantics::scalar_projection::validate_score_projection_args;

pub fn intercept_function(
    context: Option<&ScalarFunctionContext<'_>>,
    name: &str,
    args: &[ScalarExpr],
    row: &dyn RowLookup,
    evaluate: &mut dyn FnMut(&ScalarExpr) -> Result<Value, SQLError>,
) -> Result<Option<Value>, SQLError> {
    let lower = uqa_sql::semantics::builtin_function_dispatch_name(name);
    if BackendFunction::lookup(&lower).is_some()
        || is_catalog_scalar(&lower)
        || uqa_sql::semantics::large_objects::LargeObjectFunction::named(&lower).is_some()
    {
        let values = args
            .iter()
            .map(evaluate)
            .collect::<Result<Vec<_>, SQLError>>()?;
        return catalog_scalar_value(require_scalar_context(context, &lower)?, &lower, &values)
            .transpose();
    }
    match lower.as_ref() {
        "uqa_highlight" => Ok(Some(run_uqa_highlight_with_runtime(
            row,
            args,
            evaluate,
            context.map(|context| context.analyzers),
            context.map(|context| context.runtime),
        )?)),
        "score_bm25" | "score_bayesian_bm25" => {
            validate_score_projection_args(&lower, args, evaluate)?;
            let score = score_projection_value(&lower, args, row)?;
            Ok(Some(score))
        }
        "deep_learn" => Ok(Some(run_deep_learn_projection(
            &require_scalar_context(context, "deep_learn")?.models,
            args,
            evaluate,
        )?)),
        "merge_action" => Ok(Some(merge_action_value(args, row)?)),
        // UQA-native helpers keep their lenient semantics.
        "graph_create" => {
            let graphs = require_scalar_context(context, "graph_create")?.graphs;
            Ok(Some(Value::Bool(run_graph_create_with_evaluator(
                graphs, args, evaluate,
            )?)))
        }
        "graph_drop" => {
            let graphs = require_scalar_context(context, "graph_drop")?.graphs;
            Ok(Some(Value::Bool(run_graph_drop_with_evaluator(
                graphs, args, evaluate,
            )?)))
        }
        _ => Ok(None),
    }
}

fn is_catalog_scalar(name: &str) -> bool {
    ObjectPrivilegeFunction::named(name).is_some() || CatalogScalar::lookup(name).is_some()
}

fn require_scalar_context<'a, 'services>(
    context: Option<&'a ScalarFunctionContext<'services>>,
    function: &str,
) -> Result<&'a ScalarFunctionContext<'services>, SQLError> {
    context.ok_or_else(|| {
        SQLError::Unsupported(format!("{function} requires an engine-backed projection"))
    })
}
fn pg_blocking_pids_value(
    session: &dyn ScalarSession,
    arguments: &[Value],
) -> Result<Value, SQLError> {
    let name = BackendFunction::BlockingPIDs.entry().name;
    let [argument] = arguments else {
        return Err(SQLError::BadArity {
            name: name.into(),
            expected: "1".into(),
            actual: arguments.len(),
        });
    };
    let pid = match argument {
        Value::Null => return Ok(Value::Null),
        Value::Int(pid) => i32::try_from(*pid).map_err(|_| SQLError::Routine {
            sqlstate: "22003".into(),
            message: "integer out of range".into(),
        })?,
        other => {
            return Err(SQLError::TypeMismatch(format!(
                "{name} argument must be integer, got {other:?}"
            )))
        }
    };
    let pids = session.blocking_pids(pid)?;
    projection::catalog_array(
        pids.into_iter()
            .map(|pid| Value::Int(i64::from(pid)))
            .collect(),
        name,
    )
}

fn backend_value(
    context: &ScalarFunctionContext<'_>,
    function: BackendFunction,
    arguments: &[Value],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Value, SQLError> {
    use crate::catalog::replication_origins::OriginChange;
    if let Some(stats) = context.catalog.session.statistics() {
        stats.backend_routine(function.entry().oid);
    }
    match function {
        BackendFunction::DropReplicationSlot
        | BackendFunction::SyncReplicationSlots
        | BackendFunction::ResetReplicationSlot => {
            control.check()?;
            crate::catalog::replication_slots::scalar(&context.catalog, function, arguments)
        }
        BackendFunction::CreateReplicationOrigin
        | BackendFunction::DropReplicationOrigin
        | BackendFunction::ReplicationOriginOID => {
            let [value] = arguments else {
                return Err(SQLError::BadArity {
                    name: function.entry().name.into(),
                    expected: "1".into(),
                    actual: arguments.len(),
                });
            };
            let name = match value {
                Value::Null => return Ok(Value::Null),
                Value::Str(name) => name,
                _ => {
                    return Err(SQLError::TypeMismatch(format!(
                        "{} requires text",
                        function.entry().name
                    )))
                }
            };
            let change = match function {
                BackendFunction::CreateReplicationOrigin => OriginChange::Create,
                BackendFunction::DropReplicationOrigin => OriginChange::Drop,
                BackendFunction::ReplicationOriginOID => {
                    let view = context.catalog.catalog_read_view();
                    return Ok(view
                        .snapshot()
                        .definitions
                        .replication_origins
                        .get(name.as_str())
                        .map_or(Value::Null, |id| Value::Int(i64::from(id.oid().get()))));
                }
                _ => unreachable!("replication origin function"),
            };
            context
                .session
                .change_replication_origin(change, name, control)
        }
        BackendFunction::SetupReplicationOriginSession
        | BackendFunction::ResetReplicationOriginSession
        | BackendFunction::ReplicationOriginSessionIsSetup
        | BackendFunction::ReplicationOriginSessionProgress
        | BackendFunction::SetupReplicationOriginTransaction
        | BackendFunction::ResetReplicationOriginTransaction
        | BackendFunction::AdvanceReplicationOrigin
        | BackendFunction::ReplicationOriginProgress => {
            control.check()?;
            match crate::catalog::replication_origins::progress::Command::from_call(
                function, arguments,
            )? {
                None => Ok(Value::Null),
                Some(command) => context.session.replication_origin_command(command),
            }
        }
        BackendFunction::CurrentPID => {
            no_scalar_arguments(function.entry().name, arguments)?;
            Ok(Value::Int(i64::from(context.session.backend_process_id())))
        }
        BackendFunction::BlockingPIDs => pg_blocking_pids_value(context.session, arguments),
        BackendFunction::NUMAAvailable => {
            no_scalar_arguments(function.entry().name, arguments)?;
            Ok(Value::Bool(uqa_storage::numa::available()))
        }
        BackendFunction::ClearStatisticsSnapshot => {
            no_scalar_arguments(function.entry().name, arguments)?;
            context
                .catalog
                .locks
                .clear_activity_snapshot(context.catalog.session.backend_session_id());
            if let Some(statistics) = context.catalog.session.statistics() {
                statistics.clear_snapshot();
            }
            Ok(Value::Void)
        }
        operation => {
            projection::cumulative_statistics::scalar(&context.catalog, operation, arguments)
        }
    }
}

pub fn catalog_scalar_value(
    context: &ScalarFunctionContext<'_>,
    name: &str,
    arguments: &[Value],
) -> Option<Result<Value, SQLError>> {
    if let Some(function) = uqa_sql::semantics::large_objects::LargeObjectFunction::named(
        &uqa_sql::semantics::builtin_function_dispatch_name(name),
    ) {
        return Some(
            super::large_objects::evaluate(
                &context.large_objects,
                function,
                arguments.iter(),
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )
            .map(|value| {
                value
                    .into_uncontrolled()
                    .expect("uncontrolled large object result")
            }),
        );
    }
    catalog_scalar_value_with_control(
        context,
        name,
        arguments,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

fn object_privilege_value(
    context: &ScalarFunctionContext<'_>,
    function: ObjectPrivilegeFunction,
    arguments: &[Value],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Value, SQLError> {
    match function {
        ObjectPrivilegeFunction::LargeObject => {
            context
                .large_objects
                .has_privilege(&context.catalog, arguments, control)
        }
        ObjectPrivilegeFunction::Parameter => {
            let view = context.catalog.catalog_read_view();
            let definitions = &view.snapshot().definitions;
            definitions.parameter_grants.has_privilege(
                arguments,
                &context.catalog.current_role(),
                &definitions.roles,
                definitions,
                control,
            )
        }
    }
}

fn catalog_scalar_value_with_control(
    context: &ScalarFunctionContext<'_>,
    name: &str,
    arguments: &[Value],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Option<Result<Value, SQLError>> {
    let lower = uqa_sql::semantics::builtin_function_dispatch_name(name);
    if let Some(function) = BackendFunction::lookup(&lower) {
        return Some(backend_value(context, function, arguments, control));
    }
    if let Some(function) = ObjectPrivilegeFunction::named(&lower) {
        return Some(object_privilege_value(
            context, function, arguments, control,
        ));
    }
    let operation = CatalogScalar::lookup(&lower)?;
    Some(catalog_operation(
        context, operation, &lower, arguments, control,
    ))
}

fn notify(session: &dyn ScalarSession, arguments: &[Value]) -> Result<Value, SQLError> {
    let (channel, payload) = notification_arguments(arguments)?;
    session.notify(channel, payload)?;
    Ok(Value::Void)
}

fn description(
    context: &ScalarFunctionContext<'_>,
    arguments: &[Value],
    shared: bool,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Value, SQLError> {
    crate::catalog::comments::read_description(&context.catalog, arguments, shared, control)
}

fn role_operation(
    context: &ScalarFunctionContext<'_>,
    operation: CatalogScalar,
    arguments: &[Value],
) -> Result<Value, SQLError> {
    match operation {
        CatalogScalar::RoleName => {
            uqa_sql::catalog::roles::inquiry::pg_get_userbyid_value(context.roles, arguments)
        }
        CatalogScalar::RolePrivilege => uqa_sql::catalog::roles::inquiry::pg_has_role_value(
            context.names,
            context.roles,
            arguments,
        ),
        CatalogScalar::TablePrivilege => context.tables.has_table_privilege_value(arguments),
        CatalogScalar::AnyColumnPrivilege => {
            context.tables.has_any_column_privilege_value(arguments)
        }
        CatalogScalar::ColumnPrivilege => context.tables.has_column_privilege_value(arguments),
        CatalogScalar::DatabasePrivilege => {
            context.database.has_database_privilege_value(arguments)
        }
        CatalogScalar::SchemaPrivilege => context.schemas.has_schema_privilege_value(arguments),
        CatalogScalar::FunctionPrivilege => {
            has_function_privilege_value(&context.catalog, arguments)
        }
        CatalogScalar::TypePrivilege => has_type_privilege_value(&context.catalog, arguments),
        CatalogScalar::SequencePrivilege => context
            .sequence_privileges
            .has_sequence_privilege_value(arguments),

        _ => unreachable!("role or privilege inquiry"),
    }
}

pub(super) fn text_search<'a>(
    source: &dyn super::generated::GeneratedColumnCatalog,
    operation: CatalogScalar,
    mut values: impl ExactSizeIterator<Item = &'a Value>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
    let args = (values.next(), values.next(), values.len());
    let (oid, text) = match args {
        (Some(Value::Null), Some(_), 0) | (Some(_), Some(Value::Null), 0) => {
            return Ok(control.finish(Value::Null, control.empty_reservation())?)
        }
        (Some(Value::Int(oid)), Some(Value::Str(value)), 0) => (*oid, value),
        _ => {
            return Err(SQLError::Internal(
                "invalid arguments to text search conversion".into(),
            ))
        }
    };
    let oid = u32::try_from(oid)
        .map_err(|_| SQLError::Internal("invalid text search configuration OID".into()))?;
    let catalog = source.generated_catalog();
    let definitions = catalog.source.search_definitions();
    let mut emit = |notice| catalog.notices.push(notice);
    let mut conversion = uqa_sql::tsvector::Normalizer::new(&definitions, oid, &mut emit);
    match operation {
        CatalogScalar::ToTSVector => conversion.vector(text, control),
        CatalogScalar::ToTSQuery => conversion.query(text, control),
        _ => unreachable!("text search conversion"),
    }
}

fn function_definition(
    catalog: &CatalogContext<'_>,
    operation: CatalogScalar,
    arguments: &[Value],
) -> Result<Value, SQLError> {
    match operation {
        CatalogScalar::FunctionArguments => {
            projection::pg_get_function_arguments_value(catalog, arguments)
        }
        CatalogScalar::FunctionIdentityArguments => {
            projection::pg_get_function_identity_arguments_value(catalog, arguments)
        }
        CatalogScalar::FunctionResult => {
            projection::pg_get_function_result_value(catalog, arguments)
        }
        CatalogScalar::Function => projection::pg_get_functiondef_value(catalog, arguments),
        CatalogScalar::FunctionSQLBody => {
            projection::pg_get_function_sqlbody_value(catalog, arguments)
        }
        _ => unreachable!("function definition operation"),
    }
}

fn catalog_operation(
    context: &ScalarFunctionContext<'_>,
    operation: CatalogScalar,
    name: &str,
    arguments: &[Value],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Value, SQLError> {
    let catalog = &context.catalog;
    let index_visible =
        |kind| crate::catalog::index_support::visible(catalog, kind, arguments, control);
    match operation {
        CatalogScalar::ToTSVector | CatalogScalar::ToTSQuery => {
            text_search(context.session, operation, arguments.iter(), control)
                .map(|output| output.into_parts().0)
        }
        CatalogScalar::CurrentSchema | CatalogScalar::CurrentSchemas => {
            operation.search_path_value(arguments, |implicit| catalog.fetch_search_path(implicit))
        }
        CatalogScalar::TemporarySchema => no_scalar_arguments(name, arguments)
            .map(|()| projection::pg_my_temp_schema_value(&catalog.catalog_read_view())),
        CatalogScalar::OtherTemporarySchema => {
            projection::pg_is_other_temp_schema_value(&catalog.catalog_read_view(), arguments)
        }
        CatalogScalar::TriggerDepth => no_scalar_arguments(name, arguments)
            .map(|()| Value::Int(crate::mutation::triggers::trigger_depth())),
        CatalogScalar::Notify => notify(context.session, arguments),
        CatalogScalar::NotificationQueueUsage => no_scalar_arguments(name, arguments)
            .and_then(|()| context.session.notification_queue_usage())
            .map(Value::Float),
        CatalogScalar::Expression => projection::pg_get_expr_value(catalog, arguments),
        CatalogScalar::PartitionKey => projection::pg_get_partkeydef_value(catalog, arguments),
        CatalogScalar::Trigger => projection::pg_get_triggerdef_value(catalog, arguments),
        CatalogScalar::Rule => projection::pg_get_ruledef_value(catalog, arguments),
        CatalogScalar::View => projection::pg_get_viewdef_value(catalog, arguments),
        CatalogScalar::FormatType => projection::format_type_value(catalog, arguments),
        CatalogScalar::ObjectDescription => description(context, arguments, false, control),
        CatalogScalar::SharedObjectDescription => description(context, arguments, true, control),
        CatalogScalar::DescribeObject => projection::pg_describe_object_value(catalog, arguments),
        CatalogScalar::Constraint => projection::pg_get_constraintdef_value(catalog, arguments),
        CatalogScalar::FunctionArguments
        | CatalogScalar::FunctionIdentityArguments
        | CatalogScalar::FunctionResult
        | CatalogScalar::Function
        | CatalogScalar::FunctionSQLBody => function_definition(catalog, operation, arguments),
        CatalogScalar::Index => projection::pg_get_indexdef_value(catalog, arguments),
        CatalogScalar::ExtensionConfigDump => crate::catalog::extensions::configuration_dump(
            catalog,
            context.session.extension_publication(),
            name,
            arguments,
        ),
        CatalogScalar::SerialSequence => context.sequences.pg_get_serial_sequence_value(arguments),
        CatalogScalar::CollationActualVersion => {
            projection::pg_collation_actual_version(catalog, arguments, control)
        }
        CatalogScalar::SequenceData => context.sequences.pg_get_sequence_data_value(arguments),
        CatalogScalar::SequenceLastValue => {
            context.sequences.pg_sequence_last_value_value(arguments)
        }
        CatalogScalar::SequenceParameters => {
            context.sequences.pg_sequence_parameters_value(arguments)
        }
        CatalogScalar::RoleName
        | CatalogScalar::RolePrivilege
        | CatalogScalar::TablePrivilege
        | CatalogScalar::AnyColumnPrivilege
        | CatalogScalar::ColumnPrivilege
        | CatalogScalar::DatabasePrivilege
        | CatalogScalar::SchemaPrivilege
        | CatalogScalar::FunctionPrivilege
        | CatalogScalar::TypePrivilege
        | CatalogScalar::SequencePrivilege => role_operation(context, operation, arguments),
        CatalogScalar::OperatorClassVisible => index_visible(uqa_sql::ast::IndexSupportKind::Class),
        CatalogScalar::OperatorFamilyVisible => {
            index_visible(uqa_sql::ast::IndexSupportKind::Family)
        }
        CatalogScalar::OperatorVisible => {
            crate::catalog::operators::operator_is_visible(catalog, arguments, control)
        }
        CatalogScalar::ToRegproc
        | CatalogScalar::ToRegprocedure
        | CatalogScalar::ToRegoper
        | CatalogScalar::ToRegoperator
        | CatalogScalar::ToRegclass
        | CatalogScalar::ToRegcollation
        | CatalogScalar::ToRegnamespace
        | CatalogScalar::ToRegrole
        | CatalogScalar::ToRegtype => {
            let ty = operation.regobject_type().expect("OID alias operation");
            uqa_sql::expr::resolve_oid_alias(&ty, name, arguments, |ty, input| {
                projection::resolve_regobject_oid(catalog, ty, input)
            })
        }
        CatalogScalar::RelationPublishable => projection::relation_publishable(catalog, arguments),
        CatalogScalar::StatisticsDefinition
        | CatalogScalar::StatisticsColumns
        | CatalogScalar::StatisticsExpressions
        | CatalogScalar::StatisticsVisible => {
            projection::statistics_value(catalog, operation, arguments, control)
        }
    }
}

pub fn call_bound_builtin(
    context: &ScalarFunctionContext<'_>,
    binding: &uqa_sql::ast::FunctionBinding,
    arguments: &[(Option<String>, Value)],
) -> Option<Result<Value, SQLError>> {
    call_bound_builtin_with_control(
        context,
        binding,
        arguments,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .map(|result| {
        result.map(|value| {
            value
                .into_uncontrolled()
                .expect("ordinary catalog scalar result")
        })
    })
}

/// Select the catalog callback before copying any argument. Its native execution result remains separate from the destination admitted for the caller.
pub fn call_bound_builtin_with_control(
    context: &ScalarFunctionContext<'_>,
    binding: &uqa_sql::ast::FunctionBinding,
    arguments: &[(Option<String>, Value)],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Option<Result<uqa_core::memory::Produced<Value>, SQLError>> {
    use uqa_sql::catalog::builtin_routines::AGEFunction;
    if !binding.builtin {
        return None;
    }
    let age = AGEFunction::bound(binding.builtin_oid);
    if let Some(AGEFunction::Lifecycle(command)) = age {
        return Some(run_age_lifecycle(
            context.graphs,
            command,
            binding.invocation.as_deref(),
            arguments.iter().map(|(_, value)| value),
            control,
        ));
    }
    if age == Some(AGEFunction::LabelID) {
        return Some(evaluate_catalog_arguments(arguments, control, |values| {
            graph_label_value(context, values)
        }));
    }
    if let Some(uqa_sql::ast::FunctionDispatch::CatalogRecord(report)) = binding.dispatch {
        if !report.returns_set() {
            return Some(evaluate_catalog_arguments(arguments, control, |values| {
                if report.object_address() {
                    return projection::object_record(
                        &context.catalog,
                        report,
                        binding.invocation.as_deref(),
                        values,
                        control,
                    );
                }
                if report == uqa_sql::catalog::record_function::CatalogRecord::WALReceiver {
                    return projection::activity::wal::record(&context.catalog);
                }
                if report.slot_administration()
                    || report
                        == uqa_sql::catalog::record_function::CatalogRecord::ReplicationSlotStats
                {
                    return crate::catalog::replication_slots::record(
                        &context.catalog,
                        report,
                        binding.invocation.as_deref(),
                        values,
                    );
                }
                projection::cumulative_statistics::server::record(
                    context.catalog.session.statistics(),
                    report,
                    values,
                )
            }));
        }
    }
    if let Some(uqa_sql::ast::FunctionDispatch::Backend(function)) = binding.dispatch {
        return Some(evaluate_catalog_arguments(arguments, control, |values| {
            backend_value(context, function, values, control)
        }));
    }
    if let Some(uqa_sql::ast::FunctionDispatch::ObjectPrivilege(function)) = binding.dispatch {
        return Some(evaluate_catalog_arguments(arguments, control, |values| {
            object_privilege_value(context, function, values, control)
        }));
    }
    if let Some(operation) = CatalogScalar::for_call(&binding.name, Some(binding)) {
        if matches!(
            operation,
            CatalogScalar::ToTSVector | CatalogScalar::ToTSQuery
        ) {
            return Some(text_search(
                context.session,
                operation,
                arguments.iter().map(|(_, value)| value),
                control,
            ));
        }
        return Some(evaluate_catalog_arguments(arguments, control, |values| {
            catalog_operation(context, operation, &binding.name, values, control)
        }));
    }
    let name = match uqa_sql::semantics::builtin_function_dispatch_name_with_control(
        &binding.name,
        control,
    ) {
        Ok(name) => name,
        Err(error) => return Some(Err(error.into())),
    };
    if let Some(function) = uqa_sql::semantics::large_objects::LargeObjectFunction::named(&name) {
        return Some(super::large_objects::evaluate(
            &context.large_objects,
            function,
            arguments.iter().map(|(_, value)| value),
            control,
        ));
    }
    None
}

fn graph_label_value(
    context: &ScalarFunctionContext<'_>,
    values: &[Value],
) -> Result<Value, SQLError> {
    match values {
        [Value::Str(graph), Value::Str(label)] => Ok(Value::Int(
            context
                .catalog
                .catalog_read_view()
                .graph_label_identity(graph, label)?
                .map_or(0, |(id, _)| i64::from(id)),
        )),
        [Value::Null, _] | [_, Value::Null] => Err(SQLError::Routine {
            sqlstate: "22004".into(),
            message: "graph_name and label_name must not be null".into(),
        }),
        _ => Err(SQLError::Internal(
            "invalid arguments for graph label lookup".into(),
        )),
    }
}

fn evaluate_catalog_arguments(
    arguments: &[(Option<String>, Value)],
    control: &uqa_core::memory::ProductionControl<'_>,
    evaluate: impl FnOnce(&[Value]) -> Result<Value, SQLError>,
) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
    let mut values = uqa_core::memory::ProductionVec::new(*control);
    values.reserve(arguments.len())?;
    for (_, value) in arguments {
        values.push_produced(control.copy_value(value)?)?;
    }
    let values = values.finish()?;
    let value = evaluate(&values)?;
    control.check()?;
    if control.budget().is_none() {
        Ok(control.finish(value, None)?)
    } else {
        Ok(control.copy_value(&value)?)
    }
}

#[cfg(test)]
mod tests;
