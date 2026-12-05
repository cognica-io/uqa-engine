//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Validate the relation context accepted by `pg_get_expr` before opening that relation.

use super::{invalid, Field, Node, SQLError};

pub fn validate_relation(value: &Field, has_relation: bool) -> Result<(), SQLError> {
    let mut head = value;
    while let Field::List(items) = head {
        let Some(first) = items.first() else {
            return Ok(());
        };
        head = first;
    }
    if matches!(head, Field::Node(node) if node.kind == "QUERY") {
        return Err(parameter_error("input is a query, not an expression"));
    }
    validate_variables(value, has_relation, 0)
}

fn validate_variables(value: &Field, has_relation: bool, query_depth: i64) -> Result<(), SQLError> {
    match value {
        Field::Node(node) if node.kind == "VAR" => {
            if node.integer("varlevelsup")? != query_depth {
                return Ok(());
            }
            validate_range_entry(node.integer("varno")?, has_relation)?;
            validate_nulling_relations(node, has_relation)?;
        }
        Field::Node(node) if node.kind == "CURRENTOFEXPR" => {
            if query_depth != 0 {
                return Ok(());
            }
            validate_range_entry(node.integer("cvarno")?, has_relation)?;
        }
        Field::Node(node) => {
            let depth = query_depth + i64::from(node.kind == "QUERY");
            for (_, field) in &node.fields {
                validate_variables(field, has_relation, depth)?;
            }
        }
        Field::List(items) => {
            for item in items {
                validate_variables(item, has_relation, query_depth)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_range_entry(index: i64, has_relation: bool) -> Result<(), SQLError> {
    if !has_relation {
        Err(parameter_error("expression contains variables"))
    } else if index != 1 {
        Err(parameter_error(
            "expression contains variables of more than one relation",
        ))
    } else {
        Ok(())
    }
}

fn validate_nulling_relations(node: &Node, has_relation: bool) -> Result<(), SQLError> {
    let Field::List(items) = node.field("varnullingrels")? else {
        return Err(invalid("expected a bitmap of outer join relations"));
    };
    let Some((Field::Atom(marker), relations)) = items.split_first() else {
        return Err(invalid("expected a bitmap of outer join relations"));
    };
    if marker != "b" {
        return Err(invalid("expected a bitmap of outer join relations"));
    }
    for relation in relations {
        let Field::Atom(index) = relation else {
            return Err(invalid("invalid outer join relation index"));
        };
        validate_range_entry(
            index
                .parse()
                .map_err(|_| invalid("invalid outer join relation index"))?,
            has_relation,
        )?;
    }
    Ok(())
}

fn parameter_error(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message: message.into(),
    }
}
