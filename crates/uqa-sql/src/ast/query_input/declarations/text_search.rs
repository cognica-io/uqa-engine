//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};
use crate::ast::{
    TextSearchConfigurationOption, TextSearchConfigurationStmt, TextSearchMappingChange,
};

stored_struct!(TextSearchConfigurationOption {
    name: required,
    value: optional,
});
stored_enum!(TextSearchMappingChange {
    Add (value), Set (value), Replace { old: required, new: required, },
    Drop { if_exists: required, },
});
stored_enum!(TextSearchConfigurationStmt {
    Create { name: required, options: required, },
    Map { name: required, tokens: required, change: required, },
    Drop { names: required, if_exists: required, cascade: required, },
});
