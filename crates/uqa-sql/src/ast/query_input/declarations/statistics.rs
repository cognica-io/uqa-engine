//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};
use crate::ast::{AlterStatisticsAction, StatisticsKind, StatisticsSelection, StatisticsStmt};

stored_enum!(StatisticsKind {
    NDistinct,
    Dependencies,
    MCV,
});
stored_enum!(StatisticsSelection {
    Kinds (value), Unrecognized (value),
});
stored_enum!(AlterStatisticsAction {
    SetTarget (value), RenameTo (value), SetSchema (value), OwnerTo (value),
});
stored_enum!(StatisticsStmt {
    Create { name: required, table: required, keys: required, kinds: required, if_not_exists: required, },
    Alter { name: required, action: required, if_exists: required, },
    Drop { names: required, if_exists: required, cascade: required, },
});
