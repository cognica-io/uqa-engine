//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};
use crate::ast::{RowPolicyAction, RowPolicyClauses, RowPolicyStmt};

stored_struct!(RowPolicyStmt {
    table: required,
    name: required,
    action: required
});
stored_struct!(RowPolicyClauses {
    roles: required,
    using: optional,
    with_check: optional
});
stored_enum!(RowPolicyAction {
    Create { command: optional, permissive: required, clauses: required },
    Alter(value), Rename(value), Drop { if_exists: required, cascade: required },
});
