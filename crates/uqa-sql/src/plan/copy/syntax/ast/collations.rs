//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_enum!(observe crate::ast::CollationOption { From(value0), Attribute(value0) });
syntax_enum!(observe crate::ast::AlterCollationAction {
    RenameTo(value0), SetSchema(value0), OwnerTo(value0), RefreshVersion
});
syntax_enum!(observe crate::ast::CollationStmt {
    Create { name, options, if_not_exists },
    Alter { name, action }, Drop { names, if_exists, cascade }
});
