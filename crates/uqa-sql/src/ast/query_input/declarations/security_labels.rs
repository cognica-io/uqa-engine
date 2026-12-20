//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JSONToken, Native, Parts, Stored, Values};
use crate::ast::{ObjectComment, SecurityLabelStmt, SecurityLabelTarget};

stored_struct!(ObjectComment {
    target: required,
    description: optional
});

stored_struct!(SecurityLabelStmt {
    provider: optional,
    target: required,
    label: optional
});
stored_enum!(SecurityLabelTarget {
    Table (value), Column { relation: required, column: required }, View (value),
    MaterializedView (value), ForeignTable (value), Sequence (value), Type (value), Domain (value),
    Function (value), Procedure (value), Routine (value), Aggregate (value), Language (value),
    LargeObject (value), Schema (value), EventTrigger (value), Extension (value), Publication (value), Subscription (value),
    Database (value), Tablespace (value), Role (value), Unsupported, Collation (value), Statistics (value), ForeignWrapper(value), ForeignServer(value), TextSearchConfiguration(value), Operator(value), Transform(value), Cast(value), IndexSupport(value),
});
