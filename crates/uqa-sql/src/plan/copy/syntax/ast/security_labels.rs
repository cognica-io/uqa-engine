//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(observe crate::ast::ObjectComment {
    target,
    description
});

syntax_struct!(observe crate::ast::SecurityLabelStmt {
    provider,
    target,
    label
});
syntax_enum!(observe crate::ast::CatalogObjectTarget {
    Table(value0), Column { relation, column }, View(value0),
    MaterializedView(value0), ForeignTable(value0), Sequence(value0), Type(value0), Domain(value0),
    Function(value0), Procedure(value0), Routine(value0), Aggregate(value0), Language(value0),
    LargeObject(value0), Schema(value0), EventTrigger(value0), Extension(value0), Publication(value0), Subscription(value0),
    Database(value0), Tablespace(value0), Role(value0), Unsupported, Collation(value0), Statistics(value0), ForeignWrapper(value0), ForeignServer(value0), TextSearchConfiguration(value0), Operator(value0), Transform(value0), Cast(value0), IndexSupport(value0)
});
