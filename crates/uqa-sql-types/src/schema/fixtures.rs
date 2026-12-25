//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{ColumnIdentity, ColumnType, RowSchema, SchemaBuildMetadata, NULL_SLOT};
use crate::ast::InternalRelationId;
pub fn joined_layouts() -> (RowSchema, RowSchema, InternalRelationId, InternalRelationId) {
    let left_relation = InternalRelationId::allocate();
    let right_relation = InternalRelationId::allocate();
    let mut metadata = SchemaBuildMetadata {
        exact_unqualified_precedence: true,
        ..SchemaBuildMetadata::default()
    };
    metadata.aliases.extend([
        (ColumnIdentity::qualified("l", "hidden"), 2),
        (ColumnIdentity::qualified("shared", "overridden"), 7),
        (ColumnIdentity::unqualified("fallback"), 3),
    ]);
    metadata.internal.insert(left_relation.column(0), 7);
    metadata.wildcard_hidden.insert(1);
    let left = RowSchema::from_typed_parts_with_aliases_and_exact_precedence(
        vec![
            "dup".into(),
            "id".into(),
            "gone".into(),
            "a.b".into(),
            "dup".into(),
        ],
        vec![
            ColumnIdentity::qualified("q", "dup"),
            ColumnIdentity::qualified("l", "id"),
            ColumnIdentity::qualified("l", "gone"),
            ColumnIdentity::unqualified("a.b"),
            ColumnIdentity::unqualified("dup"),
        ],
        vec![Some(ColumnType::Integer); 5],
        vec![4, 1, NULL_SLOT, 6, 5],
        8,
        metadata,
    );
    let mut metadata = SchemaBuildMetadata::default();
    metadata.aliases.extend([
        (ColumnIdentity::qualified("shared", "overridden"), NULL_SLOT),
        (ColumnIdentity::qualified("l", "gone"), 3),
        (ColumnIdentity::unqualified("fallback"), 4),
    ]);
    metadata.internal.insert(right_relation.column(0), 4);
    metadata.wildcard_hidden.insert(2);
    let right = RowSchema::from_typed_parts_with_aliases_and_exact_precedence(
        vec!["id".into(), "z".into(), "dup".into()],
        vec![
            ColumnIdentity::qualified("r", "id"),
            ColumnIdentity::qualified("r", "z"),
            ColumnIdentity::qualified("q", "dup"),
        ],
        vec![Some(ColumnType::Integer); 3],
        vec![2, 0, 1],
        5,
        metadata,
    );
    (left, right, left_relation, right_relation)
}
