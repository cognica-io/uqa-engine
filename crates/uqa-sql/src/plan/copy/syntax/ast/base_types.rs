//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(observe crate::ast::CreateBaseType { name, options });
syntax_struct!(observe crate::ast::BaseTypeOption { definition, position });
