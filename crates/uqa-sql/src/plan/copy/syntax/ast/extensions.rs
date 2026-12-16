//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(crate::catalog::extensions::StoredExtension {
    oid,
    owner,
    namespace,
    relocatable,
    version,
    package,
    contract,
    prerequisites,
    members,
    configuration
});
syntax_struct!(crate::catalog::extensions::ExtensionConfiguration {
    relation,
    condition
});

syntax_enum!(observe crate::ast::ExtensionStmt {
    Create { name, if_not_exists, schema, version, cascade },
    Update { name, version }, SetSchema { name, schema },
    Member { name, add, target }, Drop { names, if_exists, cascade }
});

syntax_struct!(crate::catalog::extensions::ModelGrant {
    operation,
    grantee,
    grantor
});

syntax_struct!(crate::catalog::extensions::StoredModelInstance {
    oid,
    object_id,
    schema_generation,
    index_generation,
    storage_generation,
    owner,
    extension,
    export,
    format,
    configuration,
    grants
});

syntax_struct!(crate::catalog::extensions::SectionStatistics {
    section,
    records,
    key_bytes,
    value_bytes
});

syntax_struct!(crate::catalog::extensions::StoredModelStatistics {
    oid,
    object_id,
    index_generation,
    generation,
    sections
});
