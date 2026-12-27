//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrow the shape of a reference without owning an expression or its query.

use super::{ColumnType, FixedRecordOutput, InternalColumnRef, RowSchema};

pub enum InputReference<'a> {
    Column(&'a str),
    QualifiedColumn { qualifier: &'a str, column: &'a str },
    InternalColumn(InternalColumnRef),
    Position(usize),
    Star,
    QualifiedStar(&'a str),
}

pub trait SchemaExpression {
    fn input_reference(&self) -> Option<InputReference<'_>>;
    fn input_collation(&self, schema: &RowSchema) -> Option<u32>;
    fn uncollated(&self) -> &Self;
}

pub trait ColumnDeclaration {
    fn column_metadata(&self) -> (&str, &ColumnType, Option<u32>);
}

pub trait SetResult {
    fn fixed_record(&self) -> Option<FixedRecordOutput>;
}
