//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};
use crate::ast::{BaseTypeOption, CreateBaseType};

stored_struct!(CreateBaseType {
    name: required,
    options: required,
});
stored_struct!(BaseTypeOption {
    definition: required,
    position: optional,
});
