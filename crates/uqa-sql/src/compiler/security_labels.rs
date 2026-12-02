//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{domains::qualified_name, extract_string, routines::compile_object_with_args};
use crate::{
    ast::{SecurityLabelStmt, SecurityLabelTarget as Target},
    SQLError,
};
use pg_query::{
    protobuf::{ObjectType, SecLabelStmt, Token},
    NodeEnum,
};

pub(super) fn compile(stmt: &SecLabelStmt) -> Result<SecurityLabelStmt, SQLError> {
    use ObjectType as O;
    let malformed = || SQLError::Internal("malformed SECURITY LABEL target".into());
    let node = stmt.object.as_deref().ok_or_else(malformed)?;
    let body = node.node.as_ref().ok_or_else(malformed)?;
    let items = || match body {
        NodeEnum::List(list) => Ok(list.items.as_slice()),
        _ => Err(malformed()),
    };
    let relation = || qualified_name(items()?);
    let name = || extract_string(node);
    let routine = || match body {
        NodeEnum::ObjectWithArgs(object) => compile_object_with_args(object, "SECURITY LABEL"),
        _ => Err(malformed()),
    };
    let type_name = || match body {
        NodeEnum::TypeName(name) => Ok(super::routines::compile_transform_type(name)?.type_name),
        _ => Err(malformed()),
    };
    let target = match stmt.objtype() {
        O::ObjectTable => Target::Table(relation()?),
        O::ObjectView => Target::View(relation()?),
        O::ObjectMatview => Target::MaterializedView(relation()?),
        O::ObjectForeignTable => Target::ForeignTable(relation()?),
        O::ObjectSequence => Target::Sequence(relation()?),
        O::ObjectColumn => {
            let (column, relation) = items()?.split_last().ok_or_else(malformed)?;
            Target::Column {
                relation: qualified_name(relation)?,
                column: extract_string(column)?,
            }
        }
        O::ObjectType => Target::Type(type_name()?),
        O::ObjectDomain => Target::Domain(type_name()?),
        O::ObjectFunction => Target::Function(routine()?),
        O::ObjectProcedure => Target::Procedure(routine()?),
        O::ObjectRoutine => Target::Routine(routine()?),
        O::ObjectAggregate => Target::Aggregate(routine()?),
        O::ObjectLargeobject => Target::LargeObject(match body {
            NodeEnum::Integer(value) => value.ival.to_string(),
            NodeEnum::Float(value) => value.fval.clone(),
            _ => return Err(malformed()),
        }),
        O::ObjectLanguage => Target::Language(name()?),
        O::ObjectSchema => Target::Schema(name()?),
        O::ObjectEventTrigger => Target::EventTrigger(name()?),
        O::ObjectPublication => Target::Publication(name()?),
        O::ObjectSubscription => Target::Subscription(name()?),
        O::ObjectDatabase => Target::Database(name()?),
        O::ObjectTablespace => Target::Tablespace(name()?),
        O::ObjectRole => Target::Role(name()?),
        _ => Target::Unsupported,
    };
    Ok(SecurityLabelStmt {
        provider: (!stmt.provider.is_empty()).then(|| stmt.provider.clone()),
        target,
        label: Some(stmt.label.clone()),
    })
}

/// A protobuf scalar string combines the explicit empty literal and SQL NULL.
pub(super) fn retain_label(sql: &str, stmt: &mut SecurityLabelStmt) -> Result<(), SQLError> {
    if stmt.label.as_deref() == Some("") {
        let tokens = super::declaration_tokens(sql)?;
        if tokens.iter().rev().find(|token| **token != Token::Ascii59) == Some(&Token::NullP) {
            stmt.label = None;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Statement;

    #[test]
    fn preserves_null_empty_and_quoted_identifiers_in_each_statement_of_a_batch() {
        let commands = crate::compile(
            "SECURITY LABEL FOR \"Policy\" ON COLUMN \"A.B\".\"C.D\" IS ''; \
             SECURITY LABEL ON ROLE target IS NULL /* 'text' */; \
             SECURITY LABEL ON TABLE t IS 'NULL';",
        )
        .unwrap();
        let [Statement::SecurityLabel(first), Statement::SecurityLabel(second), Statement::SecurityLabel(third)] =
            commands.as_slice()
        else {
            panic!("three SECURITY LABEL commands")
        };
        assert_eq!(first.provider.as_deref(), Some("Policy"));
        assert!(
            matches!(&first.target, Target::Column { relation, column } if relation == "\"A.B\"" && column == "C.D")
        );
        assert_eq!(first.label.as_deref(), Some(""));
        assert_eq!(second.label, None);
        assert!(matches!(&second.target, Target::Role(name) if name == "target"));
        assert_eq!(third.label.as_deref(), Some("NULL"));
    }
}
