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

use crate::catalog::extensions::ModelGrant;
stored_struct!(ModelGrant {
    operation: required,
    grantee: required,
    grantor: required,
});

use crate::catalog::extensions::StoredModelInstance;
stored_struct!(StoredModelInstance {
    oid: required,
    object_id: required,
    schema_generation: required,
    index_generation: required,
    storage_generation: required,
    owner: required,
    extension: required,
    export: required,
    format: required,
    configuration: required,
    grants: required,
});

use crate::catalog::extensions::SectionStatistics;
stored_struct!(SectionStatistics {
    section: required,
    records: required,
    key_bytes: required,
    value_bytes: required,
});

use crate::catalog::extensions::StoredModelStatistics;
stored_struct!(StoredModelStatistics {
    oid: required,
    object_id: required,
    index_generation: required,
    generation: required,
    sections: required,
});
