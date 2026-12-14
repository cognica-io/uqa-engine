//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Enter sequence statements with fresh catalog inputs and emit notices after their transactions.
use super::{
    creation::{create_sequence_with, SequenceCreationContext},
    dispatch::{alter_sequence, SequenceAlterContext},
};
use crate::catalog::sequence::SequenceState;
use uqa_sql::{
    ast::{AlterSequence, CreateSequence},
    schema::sequences::declaration::bind_create_sequence,
    SQLError, SQLResult,
};

pub type SequenceCreationWrite<'a> =
    Box<dyn FnOnce(&SequenceCreationContext<'_>) -> Result<bool, SQLError> + 'a>;

pub trait SequenceCreationTransactions {
    fn with_sequence_creation(&self, write: SequenceCreationWrite<'_>) -> Result<bool, SQLError>;
}

pub fn run_create_sequence(
    transactions: &dyn SequenceCreationTransactions,
    notices: &crate::query::NoticeQueue,
    statement: &CreateSequence,
) -> Result<SQLResult, SQLError> {
    if !transactions.with_sequence_creation(Box::new(|context| {
        create_sequence_with(
            context,
            &statement.name,
            || {
                bind_create_sequence(context.types, &statement.declaration)
                    .map(SequenceState::from_declaration)
            },
            statement.if_not_exists,
            statement.persistence,
            &statement.ownership,
        )
    }))? {
        notices.push(
            uqa_sql::SQLNotice::notice(format!(
                "relation \"{}\" already exists, skipping",
                uqa_core::RelationIdentity::parse_reference(&statement.name)
                    .map_or_else(|_| statement.name.clone(), |(_, name)| name)
            ))
            .with_sqlstate("42P07"),
        );
    }
    Ok(SQLResult::empty())
}

pub type SequenceAlterWrite<'a> =
    Box<dyn FnOnce(&SequenceAlterContext<'_>) -> Result<bool, SQLError> + 'a>;

pub trait SequenceAlterTransactions {
    fn with_sequence_write(&self, write: SequenceAlterWrite<'_>) -> Result<bool, SQLError>;
}

pub fn run_alter_sequence(
    transactions: &dyn SequenceAlterTransactions,
    notices: &crate::query::NoticeQueue,
    statement: &AlterSequence,
) -> Result<SQLResult, SQLError> {
    if !transactions.with_sequence_write(Box::new(|context| alter_sequence(context, statement)))? {
        notices.push(uqa_sql::SQLNotice::notice(
            uqa_sql::catalog::resolution::missing_relation_notice(&statement.name)?,
        ));
    }
    Ok(SQLResult::empty())
}
