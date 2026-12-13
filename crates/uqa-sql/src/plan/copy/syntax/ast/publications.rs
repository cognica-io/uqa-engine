//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(observe crate::ast::PublishedActions {mask});
syntax_struct!(observe crate::ast::PublicationOptions {actions, via_root, stored_generated});
syntax_enum!(observe crate::ast::PublicationParameters { Valid(value), Invalid(value) });
syntax_enum!(observe crate::ast::PublicationChange { Add, Drop, Set });
syntax_enum!(observe crate::ast::PublicationMember {
    Table { relation, only, columns, filter }, Schema(value0)
});
syntax_enum!(observe crate::ast::PublicationStmt {
    Create { name, all_tables, members, options },
    Options { name, options }, Members { name, action, members },
    Rename { name, new_name }, Owner { name, owner }, Drop { names, if_exists, cascade }
});

syntax_struct!(crate::catalog::publications::StoredPublication {
    oid,
    owner,
    all_tables,
    actions,
    via_root,
    stored_generated,
    tables,
    schemas
});
syntax_struct!(crate::catalog::publications::PublishedTable {
    oid,
    relation,
    columns,
    filter
});
syntax_struct!(crate::catalog::publications::PublishedSchema { oid, namespace });
