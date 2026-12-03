//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(crate::ast::TextSearchConfigurationOption { name, value });
syntax_enum!(crate::ast::TextSearchMappingChange {
    Add(value0), Set(value0), Replace { old, new }, Drop { if_exists }
});
syntax_enum!(crate::ast::TextSearchConfigurationStmt {
    Create { name, options }, Map { name, tokens, change },
    Drop { names, if_exists, cascade }
});
