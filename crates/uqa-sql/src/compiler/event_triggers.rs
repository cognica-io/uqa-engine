//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lower database-scoped event trigger names and preserve filter expressions for catalog binding.

use super::{
    compile_qualified_name, extract_string, extract_strings, relations::option_element,
    routines::compile_role_specification, NodeEnum, Result, SQLError,
};
use crate::ast::{EventEnableMode, EventTriggerFilter, EventTriggerStmt};
use pg_query::protobuf::{
    AlterEventTrigStmt, AlterOwnerStmt, CreateEventTrigStmt, DropBehavior, DropStmt, Node,
    RenameStmt,
};

pub(super) fn create(stmt: &CreateEventTrigStmt) -> Result<EventTriggerStmt> {
    let filters = stmt
        .whenclause
        .iter()
        .map(|node| {
            let condition = option_element(node)?;
            let Some(NodeEnum::List(values)) =
                condition.arg.as_deref().and_then(|arg| arg.node.as_ref())
            else {
                return Err(SQLError::Internal(
                    "event trigger filter has no value list".into(),
                ));
            };
            Ok(EventTriggerFilter {
                variable: condition.defname.clone(),
                values: extract_strings(&values.items)?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(EventTriggerStmt::Create {
        name: stmt.trigname.clone(),
        event: stmt.eventname.clone(),
        filters,
        function: compile_qualified_name(&stmt.funcname, "CREATE EVENT TRIGGER")?,
    })
}

pub(super) fn set_enabled(stmt: &AlterEventTrigStmt) -> Result<EventTriggerStmt> {
    let mode = EventEnableMode::from_catalog_code(&stmt.tgenabled).ok_or_else(|| {
        SQLError::Internal(format!("invalid event trigger mode {:?}", stmt.tgenabled))
    })?;
    Ok(EventTriggerStmt::SetEnabled {
        name: stmt.trigname.clone(),
        mode,
    })
}

fn name(node: Option<&Node>) -> Result<String> {
    extract_string(
        node.ok_or_else(|| SQLError::Internal("ALTER EVENT TRIGGER has no name".into()))?,
    )
}

pub(super) fn rename(stmt: &RenameStmt) -> Result<EventTriggerStmt> {
    Ok(EventTriggerStmt::Rename {
        name: name(stmt.object.as_deref())?,
        new_name: stmt.newname.clone(),
    })
}

pub(super) fn owner(stmt: &AlterOwnerStmt) -> Result<EventTriggerStmt> {
    let owner = stmt
        .newowner
        .as_ref()
        .ok_or_else(|| SQLError::Internal("ALTER EVENT TRIGGER has no new owner".into()))?;
    Ok(EventTriggerStmt::Owner {
        name: name(stmt.object.as_deref())?,
        owner: compile_role_specification(owner, "ALTER EVENT TRIGGER OWNER TO")?,
    })
}

pub(super) fn drop_objects(stmt: &DropStmt) -> Result<EventTriggerStmt> {
    Ok(EventTriggerStmt::Drop {
        names: extract_strings(&stmt.objects)?,
        if_exists: stmt.missing_ok,
        cascade: stmt.behavior() == DropBehavior::DropCascade,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ast::{CommandTag, RoleSpecification},
        plan::{CommandPlan, UnifiedPlan},
    };

    #[test]
    fn event_trigger_commands_preserve_names_filters_modes_and_owner() {
        let statements = crate::compile(
            r#"CREATE EVENT TRIGGER "A.B" ON ddl_command_end
               WHEN tag IN ('create table','ALTER TABLE') EXECUTE FUNCTION ev.log();
               ALTER EVENT TRIGGER "A.B" ENABLE REPLICA;
               ALTER EVENT TRIGGER "A.B" RENAME TO "New.Name";
               ALTER EVENT TRIGGER "New.Name" OWNER TO CURRENT_USER;
               DROP EVENT TRIGGER IF EXISTS "New.Name", second CASCADE;"#,
        )
        .unwrap();
        let commands = statements
            .into_iter()
            .map(|statement| match UnifiedPlan::lower(statement) {
                UnifiedPlan::Command(command) => match *command {
                    CommandPlan::EventTrigger(stmt) => stmt,
                    other => panic!("expected event trigger DDL, got {other:?}"),
                },
                other => panic!("expected command, got {other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            commands,
            [
                EventTriggerStmt::Create {
                    name: "A.B".into(),
                    event: "ddl_command_end".into(),
                    function: "ev.log".into(),
                    filters: vec![EventTriggerFilter {
                        variable: "tag".into(),
                        values: vec!["create table".into(), "ALTER TABLE".into()]
                    }],
                },
                EventTriggerStmt::SetEnabled {
                    name: "A.B".into(),
                    mode: EventEnableMode::Replica
                },
                EventTriggerStmt::Rename {
                    name: "A.B".into(),
                    new_name: "New.Name".into()
                },
                EventTriggerStmt::Owner {
                    name: "New.Name".into(),
                    owner: RoleSpecification::CurrentUser
                },
                EventTriggerStmt::Drop {
                    names: vec!["New.Name".into(), "second".into()],
                    if_exists: true,
                    cascade: true
                },
            ]
        );
        assert_eq!(
            commands
                .iter()
                .map(EventTriggerStmt::command_tag)
                .collect::<Vec<_>>(),
            [
                CommandTag::CreateEventTrigger,
                CommandTag::AlterEventTrigger,
                CommandTag::AlterEventTrigger,
                CommandTag::AlterEventTrigger,
                CommandTag::DropEventTrigger,
            ]
        );
    }
}
