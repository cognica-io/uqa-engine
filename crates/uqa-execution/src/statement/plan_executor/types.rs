//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Type commands use the same schema transaction capabilities as the enclosing statement.

use super::UnifiedPlanExecutor;
use uqa_sql::{plan::CommandPlan, SQLError, SQLResult};

impl<S: Clone + Send + Sync + 'static> UnifiedPlanExecutor<'_, '_, S> {
    pub(super) fn execute_type_command(
        &self,
        command: &CommandPlan,
    ) -> Result<SQLResult, SQLError> {
        let inputs = self.context.schemas.inputs;
        match command {
            CommandPlan::CreateDomain(statement) => {
                crate::schema::domains::create_domain(
                    &inputs.domain_creation_context(),
                    statement.as_ref().clone(),
                )?;
            }
            CommandPlan::AlterDomain(statement) => {
                crate::schema::domains::alteration::alter_domain(
                    &inputs.domain_alter_context(),
                    statement.clone(),
                )?;
            }
            CommandPlan::CreateOperator(_)
            | CommandPlan::IndexSupport(_)
            | CommandPlan::AlterOperator(_)
            | CommandPlan::DropOperator(_)
            | CommandPlan::CreateCast(_)
            | CommandPlan::DropCast(_)
            | CommandPlan::CreateTransform(_)
            | CommandPlan::DropTransform(_) => self.execute_type_support(command)?,
            CommandPlan::CreateBaseType(statement) => {
                crate::schema::base_types::create_base_type(
                    &inputs.type_declaration_context(),
                    statement,
                )?;
            }
            CommandPlan::CreateRange(statement) => {
                crate::schema::ranges::create_range(&inputs.type_declaration_context(), statement)?;
            }
            CommandPlan::CreateEnum(statement) => {
                crate::schema::enums::create_enum(&inputs.enum_type_context(), statement.clone())?;
            }
            CommandPlan::CommentType(statement) => {
                crate::schema::types::comments::comment(
                    &inputs.type_lifecycle_context(),
                    statement.kind,
                    &statement.name,
                    statement.description.as_deref(),
                )?;
            }
            CommandPlan::CreateShellType(name) => {
                crate::schema::shell_types::create_shell(&inputs.shell_type_context(), name)?;
            }
            CommandPlan::CreateCompositeType(statement) => {
                crate::schema::composites::create_composite_type(
                    &inputs.composite_type_context(),
                    statement.clone(),
                )?;
            }
            CommandPlan::AlterEnum(statement) => {
                crate::schema::enums::alter_enum(&inputs.enum_type_context(), statement.clone())?;
            }
            CommandPlan::AlterTypeObject(statement) => {
                if let uqa_sql::ast::AlterTypeObjectAction::RenameAttribute { from, to } =
                    &statement.action
                {
                    return crate::schema::composites::renaming::rename_attribute(
                        &inputs.type_lifecycle_context().composite_attributes,
                        &inputs.table_alter_entry_context(),
                        &statement.name,
                        from,
                        to,
                    );
                }
                crate::schema::types::alter_type_object(
                    &inputs.type_lifecycle_context(),
                    statement.clone(),
                )?;
            }
            CommandPlan::GrantType(statement) => {
                self.context.schemas.extensions.grant(|grants| {
                    crate::schema::types::grant_type(
                        &inputs.type_lifecycle_context(),
                        statement,
                        grants,
                    )
                })?;
            }
            _ => {
                return Err(SQLError::Internal(
                    "non-type command reached type execution".into(),
                ))
            }
        }
        Ok(SQLResult::empty())
    }

    fn execute_type_support(&self, command: &CommandPlan) -> Result<(), SQLError> {
        self.context
            .schemas
            .type_support
            .with_type_support_write(Box::new(|context| match command {
                CommandPlan::CreateOperator(statement) => context.create_operator(statement),
                CommandPlan::IndexSupport(statement) => context.execute_index_support(statement),
                CommandPlan::AlterOperator(statement) => context.alter_operator(statement),
                CommandPlan::DropOperator(statement) => context.drop_operator(statement),
                CommandPlan::CreateCast(statement) => context.create_cast(statement),
                CommandPlan::DropCast(statement) => context.drop_cast(statement),
                CommandPlan::CreateTransform(statement) => context.create_transform(statement),
                CommandPlan::DropTransform(statement) => context.drop_transform(statement),
                _ => unreachable!("type support declaration"),
            }))
    }
}
