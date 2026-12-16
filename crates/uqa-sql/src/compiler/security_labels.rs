//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{domains::qualified_name, extract_string, routines::compile_object_with_args};
use crate::{
    ast::{CatalogObjectTarget as Target, ObjectComment, SecurityLabelStmt},
    SQLError,
};
use pg_query::{
    protobuf::{CommentStmt, Node, ObjectType, SecLabelStmt, Token},
    NodeEnum,
};

pub(super) fn compile(stmt: &SecLabelStmt) -> Result<SecurityLabelStmt, SQLError> {
    Ok(SecurityLabelStmt {
        provider: (!stmt.provider.is_empty()).then(|| stmt.provider.clone()),
        target: parse_target(stmt.objtype(), stmt.object.as_deref(), "SECURITY LABEL")?,
        label: Some(stmt.label.clone()),
    })
}

pub(super) fn compile_comment(stmt: &CommentStmt) -> Result<ObjectComment, SQLError> {
    Ok(ObjectComment {
        target: parse_target(stmt.objtype(), stmt.object.as_deref(), "COMMENT")?,
        description: (!stmt.comment.is_empty()).then(|| stmt.comment.clone()),
    })
}

pub(super) fn parse_target(
    kind: ObjectType,
    object: Option<&Node>,
    command: &str,
) -> Result<Target, SQLError> {
    use ObjectType as O;
    let malformed = || SQLError::Internal(format!("malformed {command} target"));
    let node = object.ok_or_else(malformed)?;
    let body = node.node.as_ref().ok_or_else(malformed)?;
    let items = || match body {
        NodeEnum::List(list) => Ok(list.items.as_slice()),
        _ => Err(malformed()),
    };
    let relation = || qualified_name(items()?);
    let name = || extract_string(node);
    let routine = || match body {
        NodeEnum::ObjectWithArgs(object) => compile_object_with_args(object, command),
        _ => Err(malformed()),
    };
    let type_name = || match body {
        NodeEnum::TypeName(name) => Ok(super::routines::compile_written_type(name)?.type_name),
        _ => Err(malformed()),
    };
    let target = match kind {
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
        O::ObjectOpclass | O::ObjectOpfamily => Target::IndexSupport(super::index_support::target(
            super::index_support::kind(kind).expect("class or family"),
            node,
        )?),
        O::ObjectOperator => Target::Operator(super::operator_declarations::target(node)?),
        O::ObjectCast => Target::Cast(super::casts::cast_target(node)?),
        O::ObjectTransform => Target::Transform(super::transforms::transform_target(node)?),
        O::ObjectDomain => Target::Domain(type_name()?),
        O::ObjectFunction => Target::Function(routine()?),
        O::ObjectProcedure => Target::Procedure(routine()?),
        O::ObjectRoutine => Target::Routine(routine()?),
        O::ObjectAggregate => Target::Aggregate(routine()?),
        O::ObjectLargeobject => {
            Target::LargeObject(super::tree::large_object_literal(node, command)?)
        }
        O::ObjectLanguage => Target::Language(name()?),
        O::ObjectSchema => Target::Schema(name()?),
        O::ObjectCollation => Target::Collation(super::extract_strings(items()?)?),
        O::ObjectStatisticExt => Target::Statistics(super::extract_strings(items()?)?),
        O::ObjectEventTrigger => Target::EventTrigger(name()?),
        O::ObjectExtension => Target::Extension(name()?),
        O::ObjectPublication => Target::Publication(name()?),
        O::ObjectSubscription => Target::Subscription(name()?),
        O::ObjectDatabase => Target::Database(name()?),
        O::ObjectTablespace => Target::Tablespace(name()?),
        O::ObjectRole => Target::Role(name()?),
        _ => Target::Unsupported,
    };
    Ok(target)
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
