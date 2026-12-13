//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve publication options once and preserve member order from the parse tree.

use super::{
    compile_expr, extract_string, extract_strings, range_var_name, relations::option_element,
    routines::compile_role_specification, tree::definition_option, NodeEnum, Result, SQLError,
};
use crate::ast::{
    PublicationChange, PublicationMember, PublicationOptions, PublicationParameters,
    PublicationStmt, PublishedActions,
};
use pg_query::protobuf::{
    AlterOwnerStmt, AlterPublicationAction, AlterPublicationStmt, CreatePublicationStmt,
    DropBehavior, DropStmt, Node, PublicationObjSpecType as Kind, RenameStmt,
};

fn syntax(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "42601".into(),
        message: message.into(),
    }
}

fn set<T>(slot: &mut Option<T>, parse: impl FnOnce() -> Result<T>) -> Result<()> {
    if slot.is_some() {
        return Err(syntax("conflicting or redundant options"));
    }
    *slot = Some(parse()?);
    Ok(())
}

use crate::ast::TriggerEvent;
fn actions(value: &str) -> Result<PublishedActions> {
    let mut actions = PublishedActions::default();
    let words = crate::semantics::parameters::identifier_list::split_identifier_list(value, b',')
        .ok_or_else(|| syntax("invalid list syntax in parameter \"publish\""))?;
    for word in words {
        match word.as_str() {
            "insert" => actions.enable(TriggerEvent::Insert),
            "update" => actions.enable(TriggerEvent::Update),
            "delete" => actions.enable(TriggerEvent::Delete),
            "truncate" => actions.enable(TriggerEvent::Truncate),
            _ => {
                return Err(syntax(format!(
                    "unrecognized value for publication option \"publish\": \"{word}\""
                )))
            }
        }
    }
    Ok(actions)
}

fn options(nodes: &[Node]) -> Result<PublicationOptions> {
    let mut selected = PublicationOptions::default();
    for node in nodes {
        let option = definition_option(option_element(node)?)?;
        match option.name.as_str() {
            "publish" => set(&mut selected.actions, || actions(&option.text()?))?,
            "publish_via_partition_root" => set(&mut selected.via_root, || option.boolean())?,
            "publish_generated_columns" => set(&mut selected.stored_generated, || {
                let value = option
                    .value
                    .as_ref()
                    .map(|_| option.text())
                    .transpose()?
                    .unwrap_or_default();
                let stored = if value.eq_ignore_ascii_case("stored") {
                    true
                } else if value.eq_ignore_ascii_case("none") {
                    false
                } else {
                    return Err(SQLError::Diagnostic {
                        sqlstate: "42601".into(),
                        message: format!(
                            "invalid value for publication parameter \"{}\": \"{value}\"",
                            option.name
                        ),
                        detail: Some("Valid values are \"none\" and \"stored\".".into()),
                        hint: None,
                    });
                };
                Ok(stored)
            })?,
            name => {
                return Err(syntax(format!(
                    "unrecognized publication parameter: \"{name}\""
                )))
            }
        }
    }
    Ok(selected)
}

fn parameters(nodes: &[Node]) -> PublicationParameters {
    match options(nodes) {
        Ok(options) => PublicationParameters::Valid(options),
        Err(error) => PublicationParameters::Invalid((&error).into()),
    }
}

fn malformed() -> SQLError {
    SQLError::Internal("malformed publication command".into())
}

fn member(node: &Node) -> Result<PublicationMember> {
    let Some(NodeEnum::PublicationObjSpec(object)) = node.node.as_ref() else {
        return Err(malformed());
    };
    match object.pubobjtype() {
        Kind::PublicationobjTable => {
            let table = object.pubtable.as_ref().ok_or_else(malformed)?;
            let relation = table.relation.as_ref().ok_or_else(malformed)?;
            Ok(PublicationMember::Table {
                relation: range_var_name(relation)?,
                only: !relation.inh,
                columns: extract_strings(&table.columns)?,
                filter: table
                    .where_clause
                    .as_deref()
                    .map(compile_expr)
                    .transpose()?
                    .map(Box::new),
            })
        }
        Kind::PublicationobjTablesInSchema => {
            Ok(PublicationMember::Schema(Some(object.name.clone())))
        }
        Kind::PublicationobjTablesInCurSchema => Ok(PublicationMember::Schema(None)),
        _ => Err(malformed()),
    }
}

pub(super) fn create(stmt: &CreatePublicationStmt) -> Result<PublicationStmt> {
    Ok(PublicationStmt::Create {
        name: stmt.pubname.clone(),
        all_tables: stmt.for_all_tables,
        members: stmt.pubobjects.iter().map(member).collect::<Result<_>>()?,
        options: parameters(&stmt.options),
    })
}

pub(super) fn alter(stmt: &AlterPublicationStmt) -> Result<PublicationStmt> {
    let name = stmt.pubname.clone();
    if !stmt.options.is_empty() {
        return Ok(PublicationStmt::Options {
            name,
            options: parameters(&stmt.options),
        });
    }
    let action = match stmt.action() {
        AlterPublicationAction::ApAddObjects => PublicationChange::Add,
        AlterPublicationAction::ApDropObjects => PublicationChange::Drop,
        AlterPublicationAction::ApSetObjects => PublicationChange::Set,
        AlterPublicationAction::Undefined => return Err(malformed()),
    };
    Ok(PublicationStmt::Members {
        name,
        action,
        members: stmt.pubobjects.iter().map(member).collect::<Result<_>>()?,
    })
}

pub(super) fn rename(stmt: &RenameStmt) -> Result<PublicationStmt> {
    Ok(PublicationStmt::Rename {
        name: extract_string(stmt.object.as_deref().ok_or_else(malformed)?)?,
        new_name: stmt.newname.clone(),
    })
}

pub(super) fn owner(stmt: &AlterOwnerStmt) -> Result<PublicationStmt> {
    Ok(PublicationStmt::Owner {
        name: extract_string(stmt.object.as_deref().ok_or_else(malformed)?)?,
        owner: compile_role_specification(
            stmt.newowner.as_ref().ok_or_else(malformed)?,
            "ALTER PUBLICATION OWNER TO",
        )?,
    })
}

pub(super) fn drop_objects(stmt: &DropStmt) -> Result<PublicationStmt> {
    Ok(PublicationStmt::Drop {
        names: extract_strings(&stmt.objects)?,
        if_exists: stmt.missing_ok,
        cascade: stmt.behavior() == DropBehavior::DropCascade,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ast::RoleSpecification,
        plan::{CommandPlan, UnifiedPlan},
    };

    #[test]
    fn publication_members_keep_scope_identifiers_filters_and_options() {
        let input = r#"
            CREATE PUBLICATION "Sales.X" FOR TABLE ONLY "ledger".invoices ("Paid", id) WHERE (id > 2), receipts,
                TABLES IN SCHEMA sales, "Sales"
                WITH (publish='InSert, delete, DELETE', publish_via_partition_root, publish_generated_columns='STORED');
            ALTER PUBLICATION "Sales.X" SET (publish='');
            ALTER PUBLICATION "Sales.X" ADD TABLES IN SCHEMA CURRENT_SCHEMA;
            ALTER PUBLICATION "Sales.X" DROP TABLE receipts;
            ALTER PUBLICATION "Sales.X" SET TABLE ledger.invoices;
            ALTER PUBLICATION "Sales.X" OWNER TO CURRENT_USER;
            ALTER PUBLICATION "Sales.X" RENAME TO sales;
            DROP PUBLICATION IF EXISTS sales,other CASCADE;
        "#;
        let commands = crate::compile(input)
            .unwrap()
            .into_iter()
            .map(|stmt| {
                let UnifiedPlan::Command(command) = UnifiedPlan::lower(stmt) else {
                    panic!()
                };
                let CommandPlan::Publication(value) = *command else {
                    panic!()
                };
                value
            })
            .collect::<Vec<_>>();
        let [PublicationStmt::Create {
            name,
            all_tables: false,
            members,
            options,
        }, PublicationStmt::Options { options: empty, .. }, PublicationStmt::Members {
            action: PublicationChange::Add,
            members: current,
            ..
        }, PublicationStmt::Members {
            action: PublicationChange::Drop,
            ..
        }, PublicationStmt::Members {
            action: PublicationChange::Set,
            ..
        }, PublicationStmt::Owner {
            owner: RoleSpecification::CurrentUser,
            ..
        }, PublicationStmt::Rename { new_name, .. }, PublicationStmt::Drop {
            names,
            if_exists: true,
            cascade: true,
        }] = commands.as_slice()
        else {
            panic!("{commands:?}")
        };
        assert_eq!(name, "Sales.X");
        assert_eq!(new_name, "sales");
        assert_eq!(names, &["sales", "other"]);
        assert_eq!(
            options.clone().resolve().unwrap(),
            PublicationOptions {
                actions: Some({
                    let mut actions = PublishedActions::default();
                    actions.enable(TriggerEvent::Insert);
                    actions.enable(TriggerEvent::Delete);
                    actions
                }),
                via_root: Some(true),
                stored_generated: Some(true)
            }
        );
        assert_eq!(
            empty.clone().resolve().unwrap().actions,
            Some(PublishedActions::default())
        );
        assert!(matches!(
            current.as_slice(),
            [PublicationMember::Schema(None)]
        ));
        assert!(matches!(members.as_slice(),[
            PublicationMember::Table{only:true,columns,filter:Some(_),..},
            PublicationMember::Table{only:false,filter:None,..},
            PublicationMember::Schema(Some(lower)),
            PublicationMember::Schema(Some(upper)),
        ] if columns==&["Paid","id"] && lower=="sales" && upper=="Sales"));
    }
}
