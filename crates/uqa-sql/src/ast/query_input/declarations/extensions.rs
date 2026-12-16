//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};
use crate::catalog::extensions::{ExtensionConfiguration, StoredExtension};

stored_struct!(StoredExtension {
    oid: required,
    owner: required,
    namespace: required,
    relocatable: required,
    version: required,
    package: required,
    contract: required,
    prerequisites: required,
    members: required,
    configuration: required,
});
stored_struct!(ExtensionConfiguration {
    relation: required,
    condition: required
});

use crate::ast::ExtensionStmt;
stored_enum!(ExtensionStmt {
    Create {name: required, if_not_exists: required, schema: optional, version: optional, cascade: required, },
    Update {name: required, version: optional, },
    SetSchema {name: required, schema: required, },
    Member {name: required, add: required, target: required, },
    Drop { names: required, if_exists: required, cascade: required, },
});
