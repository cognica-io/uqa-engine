//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(crate::ast::TextSearchOption { name, value });
syntax_enum!(crate::ast::TextSearchMappingChange {
    Add(value0), Set(value0), Replace { old, new }, Drop { if_exists }
});
syntax_enum!(crate::ast::TextSearchObjectKind {
    Configuration,
    Dictionary
});
syntax_enum!(crate::ast::TextSearchStmt {
    Create { name, options }, Map { name, tokens, change },
    Drop { kind, names, if_exists, cascade }
});
