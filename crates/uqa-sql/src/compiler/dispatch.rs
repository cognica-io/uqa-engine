//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parser entry point and exhaustive statement-family dispatch.

use super::administrative::{
    compile_analyze, compile_cluster, compile_explain, compile_reindex, compile_set_constraints,
    compile_transaction, compile_truncate, compile_variable_set, discard_target,
};
use super::cursors::{compile_close_cursor, compile_declare_cursor, compile_fetch_cursor};
use super::dml::{compile_delete, compile_update};
use super::drop_alter::{compile_alter_table, compile_drop, compile_rename};
use super::events::{compile_create_rule, compile_create_trigger};
use super::merge::compile_merge;
use super::relations::{
    compile_create_foreign_server, compile_create_schema, compile_create_table_as,
    compile_create_view, compile_deallocate, compile_execute, compile_prepare,
    compile_refresh_materialized_view, compile_top_level_select, defer_create_foreign_table,
    defer_create_table,
};
use super::routines::{
    compile_alter_database_setting, compile_alter_role, compile_alter_role_setting,
    compile_alter_routine, compile_alter_routine_owner, compile_call, compile_create_function,
    compile_create_role, compile_default_privileges, compile_do, compile_drop_owned,
    compile_drop_role, compile_grant, compile_grant_role, compile_reassign_owned,
};
use super::schema_moves::compile_alter_object_schema;
use super::sequences::{compile_alter_sequence, compile_create_sequence};
use super::type_lifecycle;
use super::{
    compile_create_index, compile_create_table, compile_insert, compile_values_lists, Node,
    NodeEnum, Result, SQLError, Statement,
};
use crate::ast::AlterStatisticsAction;
use crate::ast::{AlterCollationAction, CollationStmt};
use pg_query::protobuf::{ObjectType, SelectStmt};

mod production;
pub use production::parse_statements_with_control;

/// A syntactically valid statement retaining its exact source slice. Compilation is separate so an execution boundary can analyze statements in order after preceding commands have completed.
#[derive(Debug, Clone)]
pub struct ParsedStatement<'sql> {
    sql: &'sql str,
    message: &'sql str,
    positions: std::sync::Arc<super::source::StatementSource>,
    node: Box<Node>,
    settings: crate::parser::ParserSettings,
}

impl<'sql> ParsedStatement<'sql> {
    /// Original SQL, without reconstructing or rewriting the parser tree.
    pub const fn sql(&self) -> &'sql str {
        self.sql
    }

    /// Identify a direct LISTEN or UNLISTEN without semantic compilation or inspecting strings and routine bodies. Nested commands must still be checked when executed.
    pub fn is_notification_listener_command(&self) -> bool {
        matches!(
            self.node.node.as_ref(),
            Some(NodeEnum::ListenStmt(_) | NodeEnum::UnlistenStmt(_))
        )
    }

    /// Keep client stream commands typed alongside ordinary statements.
    pub fn copy_statement(&self) -> Result<Option<Box<crate::copy::CopyStatement>>> {
        match self.node.node.as_ref() {
            Some(NodeEnum::CopyStmt(statement)) => {
                crate::parser::with_settings(self.settings, || {
                    super::source::with_source(
                        std::sync::Arc::clone(&self.positions),
                        super::source::Destination::Standalone,
                        || {
                            crate::copy::compile_statement(statement)
                                .map(Box::new)
                                .map(Some)
                        },
                    )
                })
                .0
            }
            _ => Ok(None),
        }
    }

    /// Compile this statement into the engine's internal SQL representation.
    pub fn compile(&self) -> Result<Statement> {
        self.compile_for(super::source::Destination::Standalone)
    }

    /// Compile for catalog binding. Checks that depend on earlier query analysis
    /// travel with the query block that will report them.
    pub fn compile_for_binding(&self) -> Result<Statement> {
        self.compile_for(super::source::Destination::Binding)
    }

    fn compile_for(&self, destination: super::source::Destination) -> Result<Statement> {
        crate::parser::with_settings(self.settings, || {
            let mut statement = super::source::with_source(
                std::sync::Arc::clone(&self.positions),
                destination,
                || compile_stmt(&self.node),
            )?;
            if let Statement::CreateFunction(definition) = &mut statement {
                if let crate::ast::FunctionBody::Source(body) = &definition.body {
                    definition.body_origin =
                        crate::ast::RoutineBodyOrigin::capture(body, self.message);
                }
            }
            match &mut statement {
                Statement::CreateForeignServer(server) => {
                    super::foreign_servers::retain_string_presence(self.sql, server)?;
                }
                Statement::AlterForeignServer(server) => {
                    super::foreign_servers::retain_alter_version(self.sql, server)?;
                }
                Statement::SecurityLabel(label) => {
                    super::security_labels::retain_label(self.sql, label)?;
                }
                _ => {}
            }
            Ok(statement)
        })
        .0
    }
}

/// Parse an entire SQL message before exposing any statement for execution. `PostgreSQL` syntax errors reject the whole message; semantic compilation errors can be surfaced later, at the affected statement's boundary.
pub fn parse_statements(sql: &str) -> Result<Vec<ParsedStatement<'_>>> {
    parse_statements_with_control(sql, &uqa_core::memory::ProductionControl::uncontrolled()).map(
        |statements| {
            statements
                .into_uncontrolled()
                .expect("ordinary parsed statements")
        },
    )
}

/// Compile SQL syntax before catalog binding. Unqualified type identifiers such as `text` can name a domain, so a column may contain [`crate::ColumnType::Named`] even for a familiar type name. Resolve column declarations with [`crate::type_resolution::resolve_declared_column_type`] in the target catalog before using them as stored columns.
pub fn compile(sql: &str) -> Result<Vec<Statement>> {
    parse_statements(sql)?
        .iter()
        .map(ParsedStatement::compile)
        .collect()
}

pub fn resolve_deferred_create_table(
    deferred: &crate::ast::DeferredCreateTable,
) -> Result<crate::ast::CreateTable> {
    let parsed = crate::parser::parse(&deferred.definition_sql)?;
    let [raw] = parsed.protobuf.stmts.as_slice() else {
        return Err(SQLError::Internal(
            "deferred CREATE TABLE did not contain exactly one statement".into(),
        ));
    };
    let node = raw
        .stmt
        .as_deref()
        .and_then(|node| node.node.as_ref())
        .ok_or_else(|| SQLError::Internal("deferred CREATE TABLE is empty".into()))?;
    let NodeEnum::CreateStmt(stmt) = node else {
        return Err(SQLError::Internal(
            "deferred CREATE TABLE changed statement kind".into(),
        ));
    };
    let table = compile_create_table(stmt)?;
    if !table.if_not_exists
        || table.name != deferred.name
        || table.persistence != deferred.persistence
    {
        return Err(SQLError::Internal(
            "deferred CREATE TABLE changed target identity".into(),
        ));
    }
    Ok(table)
}

fn compile_create_table_statement(statement: &pg_query::protobuf::CreateStmt) -> Result<Statement> {
    if statement.if_not_exists {
        defer_create_table(statement).map(Statement::CreateTableIfNotExists)
    } else {
        compile_create_table(statement).map(Statement::CreateTable)
    }
}

fn compile_create_foreign_table_statement(
    statement: &pg_query::protobuf::CreateForeignTableStmt,
) -> Result<Statement> {
    defer_create_foreign_table(statement).map(Statement::CreateForeignTableDefinition)
}

/// `ALTER TYPE | DOMAIN ... RENAME` changes a type object; other `RENAME` forms change relations, columns, constraints and routines.
fn compile_rename_statement(statement: &pg_query::protobuf::RenameStmt) -> Result<Statement> {
    if let Some(kind) = super::index_support::kind(statement.rename_type()) {
        return super::index_support::rename(kind, statement).map(Statement::IndexSupport);
    }
    if statement.rename_type() == ObjectType::ObjectEventTrigger {
        return super::event_triggers::rename(statement).map(Statement::EventTrigger);
    }
    if statement.rename_type() == ObjectType::ObjectPublication {
        return super::publications::rename(statement).map(Statement::Publication);
    }
    if statement.rename_type() == ObjectType::ObjectSubscription {
        return super::subscriptions::rename(statement).map(Statement::Subscription);
    }
    if statement.rename_type() == ObjectType::ObjectStatisticExt {
        return super::statistics::alter(
            statement.object.as_deref(),
            AlterStatisticsAction::RenameTo(statement.newname.clone()),
        )
        .map(Statement::Statistics);
    }
    if statement.rename_type() == ObjectType::ObjectCollation {
        return super::collations::alter(
            statement.object.as_deref(),
            AlterCollationAction::RenameTo(statement.newname.clone()),
        )
        .map(Statement::Collation);
    }
    match type_lifecycle::type_object_kind(statement.rename_type()) {
        Some(kind) => type_lifecycle::compile_type_rename(statement, kind),
        None => compile_rename(statement),
    }
}

fn compile_alter_object_schema_statement(
    statement: &pg_query::protobuf::AlterObjectSchemaStmt,
) -> Result<Statement> {
    if let Some(kind) = super::index_support::kind(statement.object_type()) {
        return super::index_support::move_schema(kind, statement).map(Statement::IndexSupport);
    }
    if statement.object_type() == ObjectType::ObjectOperator {
        return super::operator_declarations::move_schema(statement).map(Statement::AlterOperator);
    }
    if statement.object_type() == ObjectType::ObjectExtension {
        return super::extensions::move_schema(statement).map(Statement::Extension);
    }
    if statement.object_type() == ObjectType::ObjectStatisticExt {
        return super::statistics::alter(
            statement.object.as_deref(),
            AlterStatisticsAction::SetSchema(statement.newschema.clone()),
        )
        .map(Statement::Statistics);
    }
    if statement.object_type() == ObjectType::ObjectCollation {
        return super::collations::alter(
            statement.object.as_deref(),
            AlterCollationAction::SetSchema(statement.newschema.clone()),
        )
        .map(Statement::Collation);
    }
    match type_lifecycle::type_object_kind(statement.object_type()) {
        Some(kind) => type_lifecycle::compile_type_set_schema(statement, kind),
        None => compile_alter_object_schema(statement),
    }
}

fn compile_alter_owner_statement(
    statement: &pg_query::protobuf::AlterOwnerStmt,
) -> Result<Statement> {
    if let Some(kind) = super::index_support::kind(statement.object_type()) {
        return super::index_support::owner(kind, statement).map(Statement::IndexSupport);
    }
    if statement.object_type() == ObjectType::ObjectStatisticExt {
        return super::statistics::owner(statement).map(Statement::Statistics);
    }
    if statement.object_type() == ObjectType::ObjectOperator {
        return super::operator_declarations::owner(statement).map(Statement::AlterOperator);
    }
    if statement.object_type() == ObjectType::ObjectPublication {
        return super::publications::owner(statement).map(Statement::Publication);
    }
    if statement.object_type() == ObjectType::ObjectSubscription {
        return super::subscriptions::owner(statement).map(Statement::Subscription);
    }
    if statement.object_type() == ObjectType::ObjectEventTrigger {
        return super::event_triggers::owner(statement).map(Statement::EventTrigger);
    }
    if statement.object_type() == ObjectType::ObjectCollation {
        return super::collations::owner(statement).map(Statement::Collation);
    }
    if statement.object_type() == ObjectType::ObjectForeignServer {
        return super::foreign_servers::compile_owner(statement);
    }
    match type_lifecycle::type_object_kind(statement.object_type()) {
        Some(kind) => type_lifecycle::compile_type_owner(statement, kind),
        None => compile_alter_routine_owner(statement),
    }
}

fn compile_grant_statement(statement: &pg_query::protobuf::GrantStmt) -> Result<Statement> {
    match type_lifecycle::type_object_kind(statement.objtype()) {
        Some(kind) => type_lifecycle::compile_grant_type(statement, kind),
        None => compile_grant(statement),
    }
}

pub(super) fn compile_stmt(node: &Node) -> Result<Statement> {
    let Some(inner) = node.node.as_ref() else {
        return Err(SQLError::Unsupported("empty statement".into()));
    };
    match inner {
        NodeEnum::CreateStmt(stmt) => compile_create_table_statement(stmt),
        NodeEnum::IndexStmt(stmt) => compile_create_index(stmt).map(Statement::CreateIndex),
        NodeEnum::InsertStmt(stmt) => compile_insert(stmt).map(Statement::Insert),
        NodeEnum::SelectStmt(stmt) => compile_select_statement(stmt),
        NodeEnum::UpdateStmt(stmt) => compile_update(stmt).map(Statement::Update),
        NodeEnum::DeleteStmt(stmt) => compile_delete(stmt).map(Statement::Delete),
        NodeEnum::DropStmt(stmt) => compile_drop(stmt),
        NodeEnum::CreateEventTrigStmt(stmt) => {
            super::event_triggers::create(stmt).map(Statement::EventTrigger)
        }
        NodeEnum::AlterEventTrigStmt(stmt) => {
            super::event_triggers::set_enabled(stmt).map(Statement::EventTrigger)
        }
        NodeEnum::CreateTrigStmt(stmt) => {
            compile_create_trigger(stmt).map(Statement::CreateTrigger)
        }
        NodeEnum::RuleStmt(stmt) => compile_create_rule(stmt).map(Statement::CreateRule),
        NodeEnum::CreatePolicyStmt(stmt) => {
            super::row_policy::create(stmt).map(Statement::RowPolicy)
        }
        NodeEnum::AlterPolicyStmt(stmt) => super::row_policy::alter(stmt).map(Statement::RowPolicy),
        NodeEnum::AlterTableStmt(stmt) => compile_alter_table(stmt),
        NodeEnum::RenameStmt(stmt) => compile_rename_statement(stmt),
        NodeEnum::AlterObjectSchemaStmt(stmt) => compile_alter_object_schema_statement(stmt),
        NodeEnum::ViewStmt(stmt) => compile_create_view(stmt),
        NodeEnum::CreateSchemaStmt(stmt) => compile_create_schema(stmt),
        NodeEnum::CreateSeqStmt(stmt) => {
            compile_create_sequence(stmt).map(Statement::CreateSequence)
        }
        NodeEnum::AlterSeqStmt(stmt) => compile_alter_sequence(stmt).map(Statement::AlterSequence),
        NodeEnum::CreateTableAsStmt(stmt) => compile_create_table_as(stmt),
        NodeEnum::RefreshMatViewStmt(stmt) => compile_refresh_materialized_view(stmt),
        NodeEnum::CreateFdwStmt(stmt) => {
            super::foreign_wrappers::compile(stmt).map(Statement::CreateForeignWrapper)
        }
        NodeEnum::CreateForeignServerStmt(stmt) => {
            compile_create_foreign_server(stmt).map(Statement::CreateForeignServer)
        }
        NodeEnum::AlterForeignServerStmt(stmt) => {
            super::foreign_servers::compile_alter(stmt).map(Statement::AlterForeignServer)
        }
        NodeEnum::CreateUserMappingStmt(_)
        | NodeEnum::AlterUserMappingStmt(_)
        | NodeEnum::DropUserMappingStmt(_) => {
            super::foreign_servers::compile_user_mapping(inner).map(Statement::UserMapping)
        }
        NodeEnum::CreateForeignTableStmt(stmt) => compile_create_foreign_table_statement(stmt),
        NodeEnum::MergeStmt(stmt) => compile_merge(stmt).map(Statement::Merge),
        NodeEnum::CreateOpFamilyStmt(stmt) => {
            super::index_support::create_family(stmt).map(Statement::IndexSupport)
        }
        NodeEnum::CreateOpClassStmt(stmt) => {
            super::index_support::create_class(stmt).map(Statement::IndexSupport)
        }
        NodeEnum::AlterOpFamilyStmt(stmt) => {
            super::index_support::change_family(stmt).map(Statement::IndexSupport)
        }
        NodeEnum::DefineStmt(stmt) if stmt.kind() == ObjectType::ObjectOperator => {
            super::operator_declarations::create(stmt).map(Statement::CreateOperator)
        }
        NodeEnum::DefineStmt(stmt) if stmt.kind() == ObjectType::ObjectCollation => {
            super::collations::create(stmt).map(Statement::Collation)
        }
        NodeEnum::AlterCollationStmt(stmt) => Ok(Statement::Collation(CollationStmt::Alter {
            name: super::extract_strings(&stmt.collname)?,
            action: AlterCollationAction::RefreshVersion,
        })),
        NodeEnum::DefineStmt(stmt) if stmt.kind() == ObjectType::ObjectTsconfiguration => {
            super::text_search::create(stmt).map(Statement::TextSearch)
        }
        NodeEnum::AlterTsconfigurationStmt(stmt) => {
            super::text_search::mapping(stmt).map(Statement::TextSearch)
        }
        NodeEnum::CreateDomainStmt(_)
        | NodeEnum::AlterDomainStmt(_)
        | NodeEnum::DefineStmt(_)
        | NodeEnum::CreateEnumStmt(_)
        | NodeEnum::CreateRangeStmt(_)
        | NodeEnum::CompositeTypeStmt(_)
        | NodeEnum::AlterEnumStmt(_) => type_lifecycle::compile_type_statement(inner),
        NodeEnum::CreateCastStmt(stmt) => super::casts::create(stmt).map(Statement::CreateCast),
        NodeEnum::CreateTransformStmt(stmt) => {
            super::transforms::create(stmt).map(Statement::CreateTransform)
        }
        other => compile_catalog_statement(other),
    }
}

fn compile_catalog_statement(node: &NodeEnum) -> Result<Statement> {
    match node {
        NodeEnum::CreateSubscriptionStmt(stmt) => {
            super::subscriptions::create(stmt).map(Statement::Subscription)
        }
        NodeEnum::AlterSubscriptionStmt(stmt) => {
            super::subscriptions::alter(stmt).map(Statement::Subscription)
        }
        NodeEnum::DropSubscriptionStmt(stmt) => Ok(Statement::Subscription(
            super::subscriptions::drop_subscription(stmt),
        )),
        NodeEnum::CreateExtensionStmt(stmt) => {
            super::extensions::create(stmt).map(Statement::Extension)
        }
        NodeEnum::AlterExtensionStmt(stmt) => {
            super::extensions::update(stmt).map(Statement::Extension)
        }
        NodeEnum::AlterExtensionContentsStmt(stmt) => {
            super::extensions::member(stmt).map(Statement::Extension)
        }
        NodeEnum::CreatePublicationStmt(stmt) => {
            super::publications::create(stmt).map(Statement::Publication)
        }
        NodeEnum::AlterPublicationStmt(stmt) => {
            super::publications::alter(stmt).map(Statement::Publication)
        }
        NodeEnum::CreateStatsStmt(stmt) => {
            super::statistics::create(stmt).map(Statement::Statistics)
        }
        NodeEnum::AlterStatsStmt(stmt) => {
            super::statistics::target(stmt).map(Statement::Statistics)
        }
        other => compile_object_or_session_statement(other),
    }
}

fn compile_object_or_session_statement(node: &NodeEnum) -> Result<Statement> {
    match node {
        NodeEnum::CommentStmt(stmt) => match type_lifecycle::type_object_kind(stmt.objtype()) {
            Some(kind) => type_lifecycle::compile_type_comment(stmt, kind),
            None => super::security_labels::compile_comment(stmt).map(Statement::CommentObject),
        },
        NodeEnum::SecLabelStmt(stmt) => {
            super::security_labels::compile(stmt).map(Statement::SecurityLabel)
        }
        NodeEnum::CreateFunctionStmt(stmt) => {
            compile_create_function(stmt).map(|f| Statement::CreateFunction(Box::new(f)))
        }
        NodeEnum::DoStmt(stmt) => compile_do(stmt),
        NodeEnum::CallStmt(stmt) => compile_call(stmt),
        NodeEnum::AlterFunctionStmt(stmt) => {
            compile_alter_routine(stmt).map(Statement::AlterRoutine)
        }
        NodeEnum::AlterOwnerStmt(stmt) => compile_alter_owner_statement(stmt),
        NodeEnum::AlterOperatorStmt(stmt) => {
            super::operator_declarations::alter(stmt).map(Statement::AlterOperator)
        }
        NodeEnum::GrantStmt(stmt) => compile_grant_statement(stmt),
        other => compile_utility_statement(other),
    }
}

fn compile_utility_statement(node: &NodeEnum) -> Result<Statement> {
    match node {
        NodeEnum::ExplainStmt(stmt) => compile_explain(stmt),
        NodeEnum::VacuumStmt(stmt) => compile_analyze(stmt),
        NodeEnum::ClusterStmt(stmt) => compile_cluster(stmt),
        NodeEnum::ReindexStmt(stmt) => compile_reindex(stmt),
        NodeEnum::TruncateStmt(stmt) => compile_truncate(stmt),
        NodeEnum::LockStmt(stmt) => super::locking::compile_lock_table(stmt),
        NodeEnum::TransactionStmt(stmt) => compile_transaction(stmt),
        NodeEnum::DeclareCursorStmt(stmt) => compile_declare_cursor(stmt),
        NodeEnum::FetchStmt(stmt) => compile_fetch_cursor(stmt),
        NodeEnum::ClosePortalStmt(stmt) => Ok(compile_close_cursor(stmt)),
        NodeEnum::PrepareStmt(stmt) => compile_prepare(stmt),
        NodeEnum::ExecuteStmt(stmt) => compile_execute(stmt),
        NodeEnum::DeallocateStmt(stmt) => compile_deallocate(stmt),
        NodeEnum::NotifyStmt(stmt) => Ok(Statement::Notify {
            channel: stmt.conditionname.clone(),
            payload: stmt.payload.clone(),
        }),
        NodeEnum::ListenStmt(stmt) => Ok(Statement::Listen {
            channel: stmt.conditionname.clone(),
        }),
        NodeEnum::UnlistenStmt(stmt) => Ok(Statement::Unlisten {
            channel: (!stmt.conditionname.is_empty()).then(|| stmt.conditionname.clone()),
        }),
        NodeEnum::GrantRoleStmt(stmt) => compile_grant_role(stmt),
        NodeEnum::CreateRoleStmt(stmt) => compile_create_role(stmt),
        NodeEnum::AlterRoleStmt(stmt) => compile_alter_role(stmt),
        NodeEnum::AlterRoleSetStmt(stmt) => compile_alter_role_setting(stmt),
        NodeEnum::AlterDatabaseSetStmt(stmt) => compile_alter_database_setting(stmt),
        NodeEnum::DropRoleStmt(stmt) => compile_drop_role(stmt),
        NodeEnum::DropOwnedStmt(stmt) => compile_drop_owned(stmt),
        NodeEnum::ReassignOwnedStmt(stmt) => compile_reassign_owned(stmt),
        NodeEnum::AlterDefaultPrivilegesStmt(stmt) => compile_default_privileges(stmt),
        NodeEnum::VariableSetStmt(stmt) => compile_variable_set(stmt),
        NodeEnum::ConstraintsSetStmt(stmt) => compile_set_constraints(stmt),
        NodeEnum::VariableShowStmt(stmt) => Ok(Statement::ShowVariable {
            name: stmt.name.clone(),
        }),
        NodeEnum::DiscardStmt(stmt) => Ok(Statement::Discard {
            target: discard_target(stmt.target)?,
        }),
        NodeEnum::LoadStmt(stmt) => Ok(Statement::Load {
            library: stmt.filename.clone(),
        }),
        other => Err(SQLError::Unsupported(other_node_label(other).into())),
    }
}

/// Standalone `VALUES (...) (...)` parses as a `SelectStmt` with an empty target list and populated values lists; it is a relation-producing statement of its own.
fn compile_select_statement(stmt: &SelectStmt) -> Result<Statement> {
    if super::tree::bare_values(stmt) {
        let rows = compile_values_lists(&stmt.values_lists)?;
        return Ok(Statement::Values { rows });
    }
    compile_top_level_select(stmt)
}

/// Statement label reported for a parser node that compilation does not support.
pub(super) fn other_node_label(node: &NodeEnum) -> &'static str {
    match node {
        NodeEnum::ExplainStmt(_) => "EXPLAIN",
        NodeEnum::ViewStmt(_) => "CREATE VIEW",
        NodeEnum::TransactionStmt(_) => "BEGIN/COMMIT/ROLLBACK",
        NodeEnum::DeclareCursorStmt(_) => "DECLARE CURSOR",
        NodeEnum::FetchStmt(_) => "FETCH/MOVE",
        NodeEnum::ClosePortalStmt(_) => "CLOSE CURSOR",
        NodeEnum::PrepareStmt(_) | NodeEnum::ExecuteStmt(_) => "PREPARE/EXECUTE",
        _ => "unknown statement",
    }
}

// -------------------------------------------------------------------------
// DROP TABLE / DROP INDEX [IF EXISTS] [CASCADE]
// -------------------------------------------------------------------------

/// Lower `DROP FUNCTION` / `DROP PROCEDURE`. Each target arrives as
/// an `ObjectWithArgs`; the argument type list (when spelled) is
/// preserved as a typed signature because routine identity includes
/// `(schema, name, argument types)`.
pub fn plan_only_for_test(sql: &str) -> Result<Vec<Statement>> {
    compile(sql)
}
