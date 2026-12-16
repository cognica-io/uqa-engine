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
