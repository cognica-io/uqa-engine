//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Command completion owned by the plan that executed, including delegated EXECUTE.

use crate::ast::{
    AlterRelationCommand, AlterRoutineKind, AlterTableAction, CommandTag, DiscardTarget, DropKind,
    TransactionStmt,
};
use crate::plan::{CommandPlan, UnifiedPlan};
use crate::SQLResult;

pub fn set_command_completion(
    plan: &UnifiedPlan,
    result: &mut SQLResult,
    transaction_failed: bool,
) {
    let command = match plan {
        UnifiedPlan::Query(_) => {
            result.command_tag = Some(format!("SELECT {}", result.rows.len()));
            return;
        }
        UnifiedPlan::Command(command) => command.as_ref(),
    };
    if matches!(
        command,
        CommandPlan::Empty
            | CommandPlan::Execute { .. }
            | CommandPlan::CreateTableAs { .. }
            | CommandPlan::CreateMaterializedView { .. }
    ) {
        // Delegated execution and optional population own their completion.
        return;
    }
    result.command_tag = Some(command_completion(command, result, transaction_failed));
}

fn command_completion(
    command: &CommandPlan,
    result: &SQLResult,
    transaction_failed: bool,
) -> String {
    match command {
        CommandPlan::Insert(_) => format!("INSERT 0 {}", result.affected_rows),
        CommandPlan::Update(_) => format!("UPDATE {}", result.affected_rows),
        CommandPlan::Delete(_) => format!("DELETE {}", result.affected_rows),
        CommandPlan::Merge(_) => format!("MERGE {}", result.affected_rows),
        CommandPlan::FetchCursor(fetch) if fetch.move_only => {
            format!("MOVE {}", result.affected_rows)
        }
        CommandPlan::FetchCursor(_) => format!("FETCH {}", result.rows.len()),
        CommandPlan::CreateTableAs { .. } | CommandPlan::CreateMaterializedView { .. } => {
            unreachable!("population execution owns completion")
        }
        CommandPlan::Execute { .. } => {
            unreachable!("EXECUTE preserves delegated command completion")
        }
        CommandPlan::Transaction(statement) => {
            transaction_completion(statement, transaction_failed).to_string()
        }
        command => command_tag_name(command).to_string(),
    }
}

/// The tag of a command without its row count, as `CreateCommandName` names a command in diagnostics such as the read-only transaction error.
pub fn command_tag_name(command: &CommandPlan) -> &'static str {
    command_tag(command).map_or("", CommandTag::name)
}

/// Select the event trigger tag for a database-local utility command.
pub fn event_trigger_tag(command: &CommandPlan) -> Option<CommandTag> {
    let supported = match command {
        CommandPlan::GrantDatabase(_) => false,
        CommandPlan::CommentObject(comment) => comment.target.supports_event_triggers(),
        CommandPlan::SecurityLabel(label) => label.target.supports_event_triggers(),
        _ => true,
    };
    command_tag(command).filter(|tag| supported && tag.supports_event_triggers())
}

/// The bound SQL command identity used by completion and event trigger selection.
#[expect(clippy::too_many_lines, reason = "exhaustive SQL command tag mapping")]
pub fn command_tag(command: &CommandPlan) -> Option<CommandTag> {
    Some(match command {
        CommandPlan::Empty => return None,
        CommandPlan::Insert(_) => CommandTag::Insert,
        CommandPlan::Update(_) => CommandTag::Update,
        CommandPlan::Delete(_) => CommandTag::Delete,
        CommandPlan::Merge(_) => CommandTag::Merge,
        CommandPlan::FetchCursor(fetch) => {
            if fetch.move_only {
                CommandTag::Move
            } else {
                CommandTag::Fetch
            }
        }
        CommandPlan::CreateTableAs {
            select_into: true, ..
        } => CommandTag::SelectInto,
        CommandPlan::CreateTableAs { .. } => CommandTag::CreateTableAs,
        CommandPlan::CreateMaterializedView { .. } => CommandTag::CreateMaterializedView,
        CommandPlan::Execute { .. } => CommandTag::Execute,
        CommandPlan::Transaction(statement) => transaction_tag(statement, false),
        CommandPlan::CreateTable(_) | CommandPlan::CreateTableIfNotExists(_) => {
            CommandTag::CreateTable
        }
        CommandPlan::CreateIndex(_) => CommandTag::CreateIndex,
        CommandPlan::RenameIndex(_) => CommandTag::AlterIndex,
        CommandPlan::Drop(statement) => match statement.kind {
            DropKind::Table => CommandTag::DropTable,
            DropKind::ForeignTable => CommandTag::DropForeignTable,
            DropKind::ForeignServer => CommandTag::DropServer,
            DropKind::ForeignWrapper => CommandTag::DropForeignDataWrapper,
            DropKind::Index => CommandTag::DropIndex,
            DropKind::View => CommandTag::DropView,
            DropKind::MaterializedView => CommandTag::DropMaterializedView,
            DropKind::Schema => CommandTag::DropSchema,
            DropKind::Sequence => CommandTag::DropSequence,
            DropKind::Domain => CommandTag::DropDomain,
            DropKind::Type => CommandTag::DropType,
        },
        CommandPlan::AlterTable(statement) => match statement.actions.as_slice() {
            [AlterTableAction::RenameTrigger { .. }] => CommandTag::AlterTrigger,
            [AlterTableAction::RenameRule { .. }] => CommandTag::AlterRule,
            [AlterTableAction::RenameColumn { command, .. }] => command.resolved_tag(),
            _ => AlterRelationCommand::Table.resolved_tag(),
        },
        CommandPlan::AlterForeignTable(_) => AlterRelationCommand::ForeignTable.resolved_tag(),
        CommandPlan::AlterView(statement) => {
            AlterRelationCommand::View(statement.kind).resolved_tag()
        }
        CommandPlan::CreateView { .. } => CommandTag::CreateView,
        CommandPlan::RefreshMaterializedView { .. } => CommandTag::RefreshMaterializedView,
        CommandPlan::CreateSchema { .. } => CommandTag::CreateSchema,
        CommandPlan::AlterSchemaOwner { .. } | CommandPlan::RenameSchema { .. } => {
            CommandTag::AlterSchema
        }
        CommandPlan::Notify { .. } => CommandTag::Notify,
        CommandPlan::Listen { .. } => CommandTag::Listen,
        CommandPlan::Unlisten { .. } => CommandTag::Unlisten,
        CommandPlan::SetVariable { .. } => CommandTag::Set,
        CommandPlan::ResetVariable { .. } | CommandPlan::ResetAllVariables => CommandTag::Reset,
        CommandPlan::SetConstraints { .. } => CommandTag::SetConstraints,
        CommandPlan::ShowVariable { .. } => CommandTag::Show,
        CommandPlan::Discard { target } => match target {
            DiscardTarget::All => CommandTag::DiscardAll,
            DiscardTarget::Plans => CommandTag::DiscardPlans,
            DiscardTarget::Sequences => CommandTag::DiscardSequences,
            DiscardTarget::Temp => CommandTag::DiscardTemp,
        },
        CommandPlan::Load { .. } => CommandTag::Load,
        CommandPlan::Explain { .. } => CommandTag::Explain,
        CommandPlan::Analyze { .. }
        | CommandPlan::AnalyzeTargets(_)
        | CommandPlan::AnalyzeWithOptions { .. } => CommandTag::Analyze,
        CommandPlan::LockTable(_) => CommandTag::LockTable,
        CommandPlan::Vacuum(_) => CommandTag::Vacuum,
        CommandPlan::Cluster(_) => CommandTag::Cluster,
        CommandPlan::Reindex(_) => CommandTag::Reindex,
        CommandPlan::Truncate { .. } => CommandTag::TruncateTable,
        CommandPlan::DeclareCursor { .. } => CommandTag::DeclareCursor,
        CommandPlan::CloseCursor { name } => {
            if name.is_some() {
                CommandTag::CloseCursor
            } else {
                CommandTag::CloseCursorAll
            }
        }
        CommandPlan::CreateSequence(_) => CommandTag::CreateSequence,
        CommandPlan::CreateCast(_) => CommandTag::CreateCast,
        CommandPlan::IndexSupport(command) => command.command_tag(),
        CommandPlan::CreateOperator(_) => CommandTag::CreateOperator,
        CommandPlan::CreateTransform(_) => CommandTag::CreateTransform,
        CommandPlan::DropCast(_) => CommandTag::DropCast,
        CommandPlan::AlterOperator(_) => CommandTag::AlterOperator,
        CommandPlan::DropOperator(_) => CommandTag::DropOperator,
        CommandPlan::DropTransform(_) => CommandTag::DropTransform,
        CommandPlan::TextSearch(stmt) => stmt.resolved_tag(),
        CommandPlan::Collation(stmt) => stmt.resolved_tag(),
        CommandPlan::Statistics(stmt) => stmt.command_tag(),
        CommandPlan::Extension(stmt) => stmt.command_tag(),
        CommandPlan::Publication(stmt) => stmt.command_tag(),
        CommandPlan::Subscription(stmt) => stmt.command_tag(),
        CommandPlan::EventTrigger(stmt) => stmt.command_tag(),
        CommandPlan::SecurityLabel(_) => CommandTag::SecurityLabel,
        CommandPlan::CreateDomain(_) => CommandTag::CreateDomain,
        CommandPlan::AlterDomain(_) => CommandTag::AlterDomain,
        CommandPlan::CommentType(_) | CommandPlan::CommentObject(_) => CommandTag::Comment,
        CommandPlan::CreateShellType(_)
        | CommandPlan::CreateEnum(_)
        | CommandPlan::CreateBaseType(_)
        | CommandPlan::CreateRange(_)
        | CommandPlan::CreateCompositeType(_) => CommandTag::CreateType,
        CommandPlan::AlterEnum(_) => CommandTag::AlterType,
        CommandPlan::AlterTypeObject(statement) => match statement.kind {
            crate::ast::TypeObjectKind::Type => CommandTag::AlterType,
            crate::ast::TypeObjectKind::Domain => CommandTag::AlterDomain,
        },
        CommandPlan::GrantType(statement) => grant_tag(statement.is_grant),
        CommandPlan::AlterSequence(_) => CommandTag::AlterSequence,
        CommandPlan::Prepare { .. } => CommandTag::Prepare,
        CommandPlan::Deallocate { name } => {
            if name.is_some() {
                CommandTag::Deallocate
            } else {
                CommandTag::DeallocateAll
            }
        }
        CommandPlan::CreateForeignWrapper(_) => CommandTag::CreateForeignDataWrapper,
        CommandPlan::CreateForeignServer(_) => CommandTag::CreateServer,
        CommandPlan::AlterForeignServer(_) => CommandTag::AlterServer,
        CommandPlan::UserMapping(mapping) => mapping.action.resolved_tag(),
        CommandPlan::GrantForeignUsage(grant) => grant_tag(grant.is_grant),
        CommandPlan::CreateForeignTable(_) | CommandPlan::CreateForeignTableDefinition(_) => {
            CommandTag::CreateForeignTable
        }
        CommandPlan::CreateFunction(statement) => {
            if statement.is_procedure {
                CommandTag::CreateProcedure
            } else {
                CommandTag::CreateFunction
            }
        }
        CommandPlan::DropFunction(statement) => {
            if statement.is_procedure {
                CommandTag::DropProcedure
            } else {
                CommandTag::DropFunction
            }
        }
        CommandPlan::AlterRoutine(statement) => alter_routine_tag(statement.kind),
        CommandPlan::AlterRoutineOwner(statement) => alter_routine_tag(statement.kind),
        CommandPlan::RenameRoutine(statement) => alter_routine_tag(statement.kind),
        CommandPlan::GrantRoutine(statement) => grant_tag(statement.is_grant),
        CommandPlan::GrantTable(statement) => grant_tag(statement.is_grant),
        CommandPlan::GrantSequence(statement) => grant_tag(statement.is_grant),
        CommandPlan::GrantDatabase(statement) => grant_tag(statement.is_grant),
        CommandPlan::GrantSchema(statement) => grant_tag(statement.is_grant),
        CommandPlan::GrantRole(statement) => {
            if statement.is_grant {
                CommandTag::GrantRole
            } else {
                CommandTag::RevokeRole
            }
        }
        CommandPlan::CreateRole(_) => CommandTag::CreateRole,
        CommandPlan::AlterRole(_) | CommandPlan::RenameRole(_) => CommandTag::AlterRole,
        CommandPlan::AlterRoleSetting(statement) => match &statement.target {
            crate::ast::RoleSettingTarget::Role { .. } => CommandTag::AlterRole,
            crate::ast::RoleSettingTarget::Database(_) => CommandTag::AlterDatabase,
        },
        CommandPlan::DropRole(_) => CommandTag::DropRole,
        CommandPlan::AlterDefaultPrivileges(_) => CommandTag::AlterDefaultPrivileges,
        CommandPlan::DropOwned(_) => CommandTag::DropOwned,
        CommandPlan::ReassignOwned(_) => CommandTag::ReassignOwned,
        CommandPlan::CreateTrigger(_) => CommandTag::CreateTrigger,
        CommandPlan::DropTrigger(_) => CommandTag::DropTrigger,
        CommandPlan::CreateRule(_) => CommandTag::CreateRule,
        CommandPlan::RowPolicy(stmt) => stmt.action.resolved_tag(),
        CommandPlan::DropRule(_) => CommandTag::DropRule,
        CommandPlan::DoBlock { .. } => CommandTag::Do,
        CommandPlan::Call { .. } => CommandTag::Call,
    })
}

pub const fn transaction_completion(statement: &TransactionStmt, failed: bool) -> &'static str {
    transaction_tag(statement, failed).name()
}

const fn transaction_tag(statement: &TransactionStmt, failed: bool) -> CommandTag {
    match statement {
        TransactionStmt::Begin | TransactionStmt::BeginWithCharacteristics(_) => CommandTag::Begin,
        TransactionStmt::Commit | TransactionStmt::CommitAndChain => {
            if failed {
                CommandTag::Rollback
            } else {
                CommandTag::Commit
            }
        }
        TransactionStmt::Rollback
        | TransactionStmt::RollbackAndChain
        | TransactionStmt::RollbackToSavepoint(_) => CommandTag::Rollback,
        TransactionStmt::Prepare(_) if failed => CommandTag::Rollback,
        TransactionStmt::Prepare(_) => CommandTag::PrepareTransaction,
        TransactionStmt::CommitPrepared(_) => CommandTag::CommitPrepared,
        TransactionStmt::RollbackPrepared(_) => CommandTag::RollbackPrepared,
        TransactionStmt::Savepoint(_) => CommandTag::Savepoint,
        TransactionStmt::ReleaseSavepoint(_) => CommandTag::Release,
        TransactionStmt::SetCharacteristics(_)
        | TransactionStmt::SetSessionCharacteristics(_)
        | TransactionStmt::SetSnapshot(_) => CommandTag::Set,
    }
}

const fn alter_routine_tag(kind: AlterRoutineKind) -> CommandTag {
    match kind {
        AlterRoutineKind::Function => CommandTag::AlterFunction,
        AlterRoutineKind::Procedure => CommandTag::AlterProcedure,
        AlterRoutineKind::Routine => CommandTag::AlterRoutine,
    }
}

const fn grant_tag(is_grant: bool) -> CommandTag {
    if is_grant {
        CommandTag::Grant
    } else {
        CommandTag::Revoke
    }
}
