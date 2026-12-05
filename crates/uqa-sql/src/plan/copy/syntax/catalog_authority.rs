//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Authority copies retain complete tuple identities, bound endpoints and privilege bits.

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(
    crate::catalog::security::table_binding::BoundTableACLEntry {
        role,
        grantor,
        privileges,
        grant_options
    }
);
syntax_struct!(crate::catalog::security::system_relations::SystemACL {
    revision,
    location,
    acl
});
syntax_struct!(
    crate::catalog::security::system_relations::SystemRelationSecurity { table, columns }
);
syntax_struct!(uqa_core::catalog_acl::RelationACLRevisions { relation, columns });
syntax_struct!(uqa_core::catalog_acl::RelationTupleLocations { relation, columns });
syntax_struct!(crate::catalog::security::BoundTableSecurity {
    role_owner,
    acl,
    column_acls,
    acl_revisions,
    tuple_locations
});
