//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};
use crate::ast::{AlterCollationAction, CollationOption, CollationStmt};

stored_enum!(CollationOption {
    From (value), Attribute (value),
});
stored_enum!(AlterCollationAction {
    RenameTo (value), SetSchema (value), OwnerTo (value), RefreshVersion,
});
stored_enum!(CollationStmt {
    Create { name: required, options: required, if_not_exists: required, },
    Alter { name: required, action: required, },
    Drop { names: required, if_exists: required, cascade: required, },
});
