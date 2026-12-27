//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_enum!(observe crate::ast::PartitionBound {
    Default,
    List(value0),
    Range { lower, upper },
    Hash { modulus, remainder }
});

syntax_struct!(observe crate::ast::PartitionIdentityOverride { column, original });

syntax_enum!(observe crate::ast::PartitionRangeDatum {
    MinValue,
    Value(value0),
    MaxValue
});

syntax_struct!(observe crate::ast::PartitionKeyCollation { oid, overrides_collation });
syntax_struct!(observe crate::ast::PartitionSpec { strategy, keys, collations });

syntax_enum!(observe crate::ast::PartitionStrategy { List, Range, Hash });

syntax_struct!(observe crate::ast::TableHierarchy {
    parents,
    parent_sequence_numbers,
    partition_spec,
    partition_access_method,
    partition_bound,
    local_columns,
    partition_identity_overrides,
    partition_inherited_key_constraints,
    partition_inherited_foreign_keys
});
