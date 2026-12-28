//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lower relation references and expression trees from `PostgreSQL`'s statistics commands.

use super::{
    compile_expr, extract_strings, range_var_name, routines::compile_role_specification,
    tree::name_list_node, NodeEnum, Result, SQLError,
};
use crate::ast::{
    AlterStatisticsAction, IndexKey, StatisticsKind, StatisticsSelection, StatisticsStmt,
};
use pg_query::protobuf::{
    AlterOwnerStmt, AlterStatsStmt, CreateStatsStmt, DropBehavior, DropStmt, Node,
};

fn malformed() -> SQLError {
    SQLError::Internal("invalid statistics statement tree".into())
}

fn key(node: &Node) -> Result<IndexKey> {
    let Some(NodeEnum::StatsElem(field)) = node.node.as_ref() else {
        return Err(malformed());
    };
    match field.expr.as_deref() {
        Some(expr) => Ok(IndexKey::Expression(Box::new(compile_expr(expr)?))),
        None if !field.name.is_empty() => Ok(IndexKey::Column(field.name.clone())),
        None => Err(malformed()),
    }
}

fn select_kinds(names: Vec<String>) -> StatisticsSelection {
    let mut kinds = Vec::new();
    for name in names {
        let Some(kind) = StatisticsKind::ALL.into_iter().find(|k| k.name() == name) else {
            return StatisticsSelection::Unrecognized(name);
        };
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    StatisticsSelection::Kinds(kinds)
}

pub(super) fn create(stmt: &CreateStatsStmt) -> Result<StatisticsStmt> {
    let [relation] = stmt.relations.as_slice() else {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "only a single relation is allowed in CREATE STATISTICS".into(),
        });
    };
    let Some(NodeEnum::RangeVar(table)) = relation.node.as_ref() else {
        return Err(malformed());
    };
    let kinds = select_kinds(extract_strings(&stmt.stat_types)?);
    Ok(StatisticsStmt::Create {
        table: range_var_name(table)?,
        name: extract_strings(&stmt.defnames)?,
        keys: stmt.exprs.iter().map(key).collect::<Result<_>>()?,
        kinds,
        if_not_exists: stmt.if_not_exists,
    })
}

pub(super) fn target_value(node: Option<&Node>) -> Result<Option<i32>> {
    match node.and_then(|node| node.node.as_ref()) {
        None => Ok(None),
        Some(NodeEnum::Integer(int)) => Ok(Some(int.ival)),
        _ => Err(malformed()),
    }
}

pub(super) fn target(stmt: &AlterStatsStmt) -> Result<StatisticsStmt> {
    let target = target_value(stmt.stxstattarget.as_deref())?;
    Ok(StatisticsStmt::Alter {
        name: extract_strings(&stmt.defnames)?,
        action: AlterStatisticsAction::SetTarget(target),
        if_exists: stmt.missing_ok,
    })
}

pub(super) fn alter(
    object: Option<&Node>,
    action: AlterStatisticsAction,
) -> Result<StatisticsStmt> {
    Ok(StatisticsStmt::Alter {
        name: name_list_node(object.ok_or_else(malformed)?)?,
        action,
        if_exists: false,
    })
}

pub(super) fn owner(stmt: &AlterOwnerStmt) -> Result<StatisticsStmt> {
    let owner = stmt.newowner.as_ref().ok_or_else(malformed)?;
    alter(
        stmt.object.as_deref(),
        AlterStatisticsAction::OwnerTo(compile_role_specification(
            owner,
            "ALTER STATISTICS OWNER TO",
        )?),
    )
}

pub(super) fn drop_objects(stmt: &DropStmt) -> Result<StatisticsStmt> {
    Ok(StatisticsStmt::Drop {
        names: stmt
            .objects
            .iter()
            .map(name_list_node)
            .collect::<Result<_>>()?,
        if_exists: stmt.missing_ok,
        cascade: stmt.behavior() == DropBehavior::DropCascade,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ast::{CatalogObjectTarget, RoleSpecification, Statement},
        plan::{CommandPlan, UnifiedPlan},
    };

    #[test]
    fn declarations_retain_statistics_identity_and_expression_order() {
        let input = r#"
            CREATE STATISTICS IF NOT EXISTS "A"."a.b" (mcv, dependencies, mcv)
              ON b, (a), (a + b) FROM data;
            ALTER STATISTICS IF EXISTS "A"."a.b" SET STATISTICS 7;
            ALTER STATISTICS "A"."a.b" SET STATISTICS DEFAULT;
            ALTER STATISTICS "A"."a.b" OWNER TO CURRENT_USER;
            ALTER STATISTICS "A"."a.b" RENAME TO "c.d";
            ALTER STATISTICS "A"."c.d" SET SCHEMA public;
            DROP STATISTICS IF EXISTS public."c.d", other CASCADE;
        "#;
        let statements = crate::compile(input).unwrap();
        let commands = statements
            .into_iter()
            .map(|statement| {
                let UnifiedPlan::Command(command) = UnifiedPlan::lower(statement) else {
                    panic!("expected command");
                };
                let CommandPlan::Statistics(command) = *command else {
                    panic!("expected statistics");
                };
                command
            })
            .collect::<Vec<_>>();
        let [StatisticsStmt::Create {
            name,
            table,
            keys,
            kinds,
            if_not_exists: true,
        }, middle @ .., StatisticsStmt::Drop {
            names,
            if_exists: true,
            cascade: true,
        }] = commands.as_slice()
        else {
            panic!("{commands:?}")
        };
        assert_eq!(name, &["A", "a.b"]);
        assert_eq!(table, "data");
        assert_eq!(
            kinds,
            &StatisticsSelection::Kinds(vec![StatisticsKind::MCV, StatisticsKind::Dependencies])
        );
        assert!(
            matches!(keys.as_slice(),[IndexKey::Column(b), IndexKey::Expression(a), IndexKey::Expression(_)] if b=="b" && matches!(&**a,crate::ast::Expr::Column(_)))
        );
        assert_eq!(names[0], ["public", "c.d"]);
        assert_eq!(names[1], ["other"]);
        use AlterStatisticsAction::{OwnerTo, RenameTo, SetSchema, SetTarget};
        let actions = [
            SetTarget(Some(7)),
            SetTarget(None),
            OwnerTo(RoleSpecification::CurrentUser),
            RenameTo("c.d".into()),
            SetSchema("public".into()),
        ];
        assert_eq!(middle.len(), actions.len());
        for (index, (statement, expected)) in middle.iter().zip(actions).enumerate() {
            let StatisticsStmt::Alter {
                name,
                action,
                if_exists,
            } = statement
            else {
                panic!()
            };
            assert_eq!(
                name,
                &[
                    "A",
                    if index + 1 == middle.len() {
                        "c.d"
                    } else {
                        "a.b"
                    }
                ]
            );
            assert_eq!(action, &expected);
            assert_eq!(*if_exists, index == 0);
        }
    }

    #[test]
    fn statistics_comment_is_not_a_relation_comment() {
        let statements = crate::compile(r#"COMMENT ON STATISTICS app."a.b" IS 'k'"#).unwrap();
        let [Statement::CommentObject(comment)] = statements.as_slice() else {
            panic!()
        };
        assert!(
            matches!(&comment.target,CatalogObjectTarget::Statistics(name) if name==&["app","a.b"])
        );
        assert_eq!(comment.description.as_deref(), Some("k"));
    }
}
