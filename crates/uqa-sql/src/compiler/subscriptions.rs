//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Subscription statement lowering. Remote publication names need no local lookup.

use super::{
    extract_string, extract_strings,
    relations::option_element,
    routines::compile_role_specification,
    tree::{definition_option, set_definition_option as set},
    Result, SQLError,
};
use crate::{
    ast::{
        DefinitionOption, PublicationChange, SubscriptionAction as Action, SubscriptionOptions,
        SubscriptionSlot, SubscriptionStmt, SubscriptionStream,
    },
    catalog::{
        operators::OperandType, replication_origins::ReplicationOriginID, replication_slots,
    },
    semantics::parameters::{catalog::SYNCHRONOUS_COMMIT, value::parse_setting},
};
use pg_query::protobuf::{
    AlterOwnerStmt, AlterSubscriptionStmt, AlterSubscriptionType as Kind, CreateSubscriptionStmt,
    DropBehavior, DropSubscriptionStmt, Node, RenameStmt,
};
use uqa_core::Value;

fn syntax(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "42601".into(),
        message: message.into(),
    }
}

fn malformed() -> SQLError {
    SQLError::Internal("incomplete subscription command".into())
}

#[derive(Default)]
struct Options {
    connect: Option<bool>,
    enabled: Option<bool>,
    create_slot: Option<bool>,
    copy_data: Option<bool>,
    refresh: Option<bool>,
    skip: Option<u64>,
    settings: SubscriptionOptions,
}

#[derive(Clone, Copy)]
enum Scope {
    Create,
    Set,
    Publications,
    Refresh,
    Enabled,
    Skip,
}

fn streaming(option: &DefinitionOption) -> Result<SubscriptionStream> {
    if option.value.is_some() && option.text()?.eq_ignore_ascii_case("parallel") {
        return Ok(SubscriptionStream::Parallel);
    }
    match option.boolean() {
        Ok(true) => Ok(SubscriptionStream::On),
        Ok(false) => Ok(SubscriptionStream::Off),
        Err(_) => Err(syntax(format!(
            "{} requires a Boolean value or \"parallel\"",
            option.name
        ))),
    }
}

fn skip(option: &DefinitionOption) -> Result<u64> {
    let text = option.text()?;
    if text == SubscriptionSlot::NONE {
        return Ok(0);
    }
    let value = crate::expr::cast_value(
        &Value::Str(text.into_owned()),
        OperandType::LogSequenceNumber.catalog_name(),
    )?;
    let Value::LogSequenceNumber(position) = value else {
        return Err(malformed());
    };
    if position.0 == 0 {
        return Err(SQLError::Routine {
            sqlstate: "22023".into(),
            message: format!("invalid WAL location (LSN): {position}"),
        });
    }
    Ok(position.0)
}

fn settings(options: &mut SubscriptionOptions, option: &DefinitionOption) -> Result<bool> {
    match option.name.as_str() {
        "slot_name" => set(&mut options.slot, || {
            let name = option.text()?;
            Ok(if name == SubscriptionSlot::NONE {
                SubscriptionSlot::None
            } else {
                replication_slots::validate_name(&name)?;
                SubscriptionSlot::Named(name.into_owned())
            })
        })?,
        "binary" => set(&mut options.binary, || option.boolean())?,
        "streaming" => set(&mut options.streaming, || streaming(option))?,
        "two_phase" => set(&mut options.two_phase, || option.boolean())?,
        "disable_on_error" => set(&mut options.disable_on_error, || option.boolean())?,
        "password_required" => set(&mut options.password_required, || option.boolean())?,
        "run_as_owner" => set(&mut options.run_as_owner, || option.boolean())?,
        "failover" => set(&mut options.failover, || option.boolean())?,
        "origin" => set(&mut options.origin, || {
            let origin = option.text()?;
            if !ReplicationOriginID::valid_filter(&origin) {
                return Err(SQLError::Routine {
                    sqlstate: "22023".into(),
                    message: format!("unrecognized origin value: \"{origin}\""),
                });
            }
            Ok(origin.into_owned())
        })?,
        name if name == SYNCHRONOUS_COMMIT.name => set(&mut options.synchronous_commit, || {
            let value = option.text()?;
            parse_setting(&SYNCHRONOUS_COMMIT, &value)?;
            Ok(value.into_owned())
        })?,
        _ => return Ok(false),
    }
    Ok(true)
}

fn options(scope: Scope, nodes: &[Node]) -> Result<Options> {
    let mut selected = Options::default();
    for node in nodes {
        let option = definition_option(option_element(node)?)?;
        match (scope, option.name.as_str()) {
            (Scope::Create, "connect") => set(&mut selected.connect, || option.boolean())?,
            (Scope::Create, "create_slot") => set(&mut selected.create_slot, || option.boolean())?,
            (Scope::Create | Scope::Enabled, "enabled") => {
                set(&mut selected.enabled, || option.boolean())?;
            }
            (Scope::Create | Scope::Publications | Scope::Refresh, "copy_data") => {
                set(&mut selected.copy_data, || option.boolean())?;
            }
            (Scope::Publications, "refresh") => set(&mut selected.refresh, || option.boolean())?,
            (Scope::Skip, "lsn") => set(&mut selected.skip, || skip(&option))?,
            (Scope::Create | Scope::Set, _) if settings(&mut selected.settings, &option)? => {}
            (_, name) => {
                return Err(syntax(format!(
                    "unrecognized subscription parameter: \"{name}\""
                )))
            }
        }
    }
    Ok(selected)
}

pub(super) fn create(statement: &CreateSubscriptionStmt) -> Result<SubscriptionStmt> {
    let opts = options(Scope::Create, &statement.options)?;
    let connect = opts.connect.unwrap_or(true);
    let enabled = opts.enabled.unwrap_or(connect);
    let create_slot = opts.create_slot.unwrap_or(connect);
    let copy_data = opts.copy_data.unwrap_or(connect);
    for (name, value) in [
        ("enabled", enabled),
        ("create_slot", create_slot),
        ("copy_data", copy_data),
    ] {
        if !connect && value {
            return Err(syntax(format!(
                "connect = false and {name} = true are mutually exclusive options"
            )));
        }
    }
    if matches!(opts.settings.slot, Some(SubscriptionSlot::None)) {
        for (name, value, explicit) in [
            ("enabled", enabled, opts.enabled),
            ("create_slot", create_slot, opts.create_slot),
        ] {
            if value {
                if explicit.is_some() {
                    return Err(syntax(format!(
                        "slot_name = NONE and {name} = true are mutually exclusive options"
                    )));
                }
                return Err(syntax(format!(
                    "subscription with slot_name = NONE must also set {name} = false"
                )));
            }
        }
    }
    Ok(SubscriptionStmt {
        name: statement.subname.clone(),
        action: Action::Create {
            connection: statement.conninfo.clone(),
            publications: extract_strings(&statement.publication)?,
            connect,
            enabled,
            create_slot,
            copy_data,
            options: opts.settings,
        },
    })
}

fn alter_action(statement: &AlterSubscriptionStmt) -> Result<Action> {
    let read = |scope| options(scope, &statement.options);
    let action = match statement.kind() {
        Kind::AlterSubscriptionOptions => Action::Options(read(Scope::Set)?.settings),
        Kind::AlterSubscriptionConnection => Action::Connection(statement.conninfo.clone()),
        kind @ (Kind::AlterSubscriptionSetPublication
        | Kind::AlterSubscriptionAddPublication
        | Kind::AlterSubscriptionDropPublication) => {
            let opts = read(Scope::Publications)?;
            let action = match kind {
                Kind::AlterSubscriptionSetPublication => PublicationChange::Set,
                Kind::AlterSubscriptionAddPublication => PublicationChange::Add,
                Kind::AlterSubscriptionDropPublication => PublicationChange::Drop,
                _ => unreachable!(),
            };
            Action::Publications {
                action,
                publications: extract_strings(&statement.publication)?,
                refresh: opts.refresh.unwrap_or(true),
                copy_data: opts.copy_data.unwrap_or(true),
            }
        }
        Kind::AlterSubscriptionRefresh => Action::Refresh {
            copy_data: read(Scope::Refresh)?.copy_data.unwrap_or(true),
        },
        Kind::AlterSubscriptionEnabled => {
            Action::Enabled(read(Scope::Enabled)?.enabled.ok_or_else(malformed)?)
        }
        Kind::AlterSubscriptionSkip => Action::Skip(read(Scope::Skip)?.skip.ok_or_else(malformed)?),
        Kind::Undefined => return Err(malformed()),
    };
    Ok(action)
}

pub(super) fn alter(statement: &AlterSubscriptionStmt) -> Result<SubscriptionStmt> {
    let action = match alter_action(statement) {
        Ok(action) => action,
        Err(e @ (SQLError::Memory(_) | SQLError::Cancelled(_) | SQLError::Internal(_))) => {
            return Err(e)
        }
        Err(e) => Action::InvalidOptions {
            refresh: matches!(statement.kind(), Kind::AlterSubscriptionRefresh),
            error: Box::new(crate::ast::DeferredSQLError::from(&e)),
        },
    };
    Ok(SubscriptionStmt {
        name: statement.subname.clone(),
        action,
    })
}

pub(super) fn drop_subscription(statement: &DropSubscriptionStmt) -> SubscriptionStmt {
    SubscriptionStmt {
        name: statement.subname.clone(),
        action: Action::Drop {
            if_exists: statement.missing_ok,
            cascade: statement.behavior() == DropBehavior::DropCascade,
        },
    }
}

pub(super) fn rename(stmt: &RenameStmt) -> Result<SubscriptionStmt> {
    Ok(SubscriptionStmt {
        name: extract_string(stmt.object.as_deref().ok_or_else(malformed)?)?,
        action: Action::Rename(stmt.newname.clone()),
    })
}

pub(super) fn owner(stmt: &AlterOwnerStmt) -> Result<SubscriptionStmt> {
    Ok(SubscriptionStmt {
        name: extract_string(stmt.object.as_deref().ok_or_else(malformed)?)?,
        action: Action::Owner(compile_role_specification(
            stmt.newowner.as_ref().ok_or_else(malformed)?,
            "ALTER SUBSCRIPTION OWNER TO",
        )?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{CommandPlan, UnifiedPlan};

    #[test]
    fn subscription_commands_preserve_remote_identifiers_and_typed_options() {
        let sql = r#"
          CREATE SUBSCRIPTION "Destination" CONNECTION 'dbname=test' PUBLICATION inventory, "Other.Feed"
              WITH (connect=false, slot_name=NONE, streaming=parallel, origin='NoNe', synchronous_commit='REMOTE_APPLY');
          ALTER SUBSCRIPTION "Destination" ADD PUBLICATION current_set WITH (refresh=false);
          ALTER SUBSCRIPTION "Destination" DISABLE;
          ALTER SUBSCRIPTION "Destination" SKIP (lsn='FFFFFFFF/FFFFFFFF');
          ALTER SUBSCRIPTION "Destination" SKIP (lsn=NONE);
          ALTER SUBSCRIPTION "Destination" CONNECTION 'dbname=remote';
          ALTER SUBSCRIPTION "Destination" OWNER TO CURRENT_USER;
          ALTER SUBSCRIPTION "Destination" RENAME TO destination;
          DROP SUBSCRIPTION IF EXISTS destination CASCADE;
        "#;
        let commands = crate::compile(sql)
            .unwrap()
            .into_iter()
            .map(|stmt| {
                let UnifiedPlan::Command(command) = UnifiedPlan::lower(stmt) else {
                    panic!()
                };
                let CommandPlan::Subscription(value) = *command else {
                    panic!()
                };
                value
            })
            .collect::<Vec<_>>();
        let [create, add, disable, skip, reset, connection, owner, rename, drop] =
            commands.as_slice()
        else {
            panic!("{commands:?}")
        };
        assert_eq!(create.name, "Destination");
        assert!(!format!("{create:?} {connection:?}").contains("dbname="));
        assert_eq!(
            create.command_tag(),
            crate::ast::CommandTag::CreateSubscription
        );
        assert_eq!(
            connection.command_tag(),
            crate::ast::CommandTag::AlterSubscription
        );
        assert_eq!(drop.command_tag(), crate::ast::CommandTag::DropSubscription);
        let Action::Create {
            connect: false,
            enabled: false,
            create_slot: false,
            copy_data: false,
            options,
            publications,
            ..
        } = &create.action
        else {
            panic!("{create:?}")
        };
        assert_eq!(publications, &["inventory", "Other.Feed"]);
        assert_eq!(options.origin.as_deref(), Some("NoNe"));
        assert_eq!(options.synchronous_commit.as_deref(), Some("REMOTE_APPLY"));
        assert_eq!(options.streaming, Some(SubscriptionStream::Parallel));
        assert!(matches!(options.slot, Some(SubscriptionSlot::None)));
        assert!(matches!(
            add.action,
            Action::Publications {
                action: PublicationChange::Add,
                refresh: false,
                ..
            }
        ));
        assert!(matches!(disable.action, Action::Enabled(false)));
        assert!(matches!(skip.action, Action::Skip(u64::MAX)));
        assert!(matches!(reset.action, Action::Skip(0)));
        assert!(matches!(&connection.action,Action::Connection(s) if s=="dbname=remote"));
        assert!(matches!(owner.action, Action::Owner(_)));
        assert!(matches!(&rename.action,Action::Rename(s) if s=="destination"));
        assert!(matches!(
            drop.action,
            Action::Drop {
                if_exists: true,
                cascade: true
            }
        ));
    }
}
