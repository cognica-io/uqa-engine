//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{ColumnIdentity, ColumnType, RowSchema};
#[test]
fn name_type_and_collation_probes_borrow_each_visible_and_hidden_identity() {
    use crate::{schema::ProjectedSlot, ScalarExpr};
    let qualifier = "q".repeat(4096);
    let name = "n".repeat(4096);
    let schema = RowSchema::with_qualified_types(
        &qualifier,
        vec![name.clone()],
        vec![Some(ColumnType::Text)],
    )
    .with_column_collations([Some(950)]);
    let schema = RowSchema::with_identity_aliases(
        &schema,
        &[
            (ColumnIdentity::unqualified("alias"), 0),
            (ColumnIdentity::qualified("other", "alias"), 0),
        ],
    );
    let schema = RowSchema::with_typed_virtual_identities(
        &schema,
        &[
            (
                ColumnIdentity::unqualified("virtual"),
                Some(ColumnType::Text),
            ),
            (
                ColumnIdentity::qualified("v", "virtual"),
                Some(ColumnType::Text),
            ),
        ],
    );
    let alias = ScalarExpr::QualifiedColumn {
        qualifier: "other".into(),
        column: "alias".into(),
    };
    let projected = Some(ProjectedSlot::BoundInput {
        physical: Some(0),
        collation: Some(950),
    });
    let allocation = allocation_counter::measure(|| {
        for _ in 0..16 {
            assert!(schema.has_qualified_column(&qualifier, &name));
            assert!(schema.has_unqualified_column("virtual"));
            assert!(!schema.has_qualified_column("missing", &name));
            assert!(!schema.qualified_column_is_ambiguous(&qualifier, &name));
            assert_eq!(schema.qualified_position(&qualifier, &name), Some(0));
            assert_eq!(
                schema.qualified_type("v", "virtual"),
                Some(&ColumnType::Text)
            );
            assert_eq!(schema.type_of("alias"), Some(&ColumnType::Text));
            assert_eq!(schema.type_of("virtual"), Some(&ColumnType::Text));
            assert_eq!(schema.type_of("missing"), None);
            assert_eq!(schema.qualified_collation(&qualifier, &name), Some(950));
            assert_eq!(schema.collation_of("alias"), Some(950));
            assert_eq!(schema.collation_of("virtual"), Some(100));
            assert_eq!(schema.projection_input(&alias), projected);
        }
    });
    assert_eq!(allocation.count_total, 0, "{allocation:?}");
}
